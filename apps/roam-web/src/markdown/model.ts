import {
	type ActorKind,
	type AgentTextEdit,
	type ArticulatedDoc,
	type ArticulatedOp,
	type TextAnchor,
	anchorOf,
	applyAgentEdits,
	applyArticulatedOp,
	createArticulatedDoc,
	diffTextToArticulatedOps,
	docText,
	placeOf,
} from "./articulated.ts";

export type DocumentRole = "editor" | "readonly";

export type MarkdownRevision = {
	readonly rev: number;
	readonly text: string;
	readonly author: string;
	readonly actorKind: ActorKind;
	readonly summary: string;
	readonly timestampMs: number;
	readonly restoredFromRev?: number;
};

export type CommentStatus = "active" | "stale";
export type StaleAnchorReason = "deleted" | "split" | "unknown_lineage";

export type InlineComment = {
	readonly id: string;
	readonly author: string;
	readonly body: string;
	readonly anchor: TextAnchor;
	readonly originalQuote: string;
	readonly status: CommentStatus;
	readonly staleReason?: StaleAnchorReason;
	readonly currentQuote: string;
	readonly currentRange?: { readonly from: number; readonly to: number };
	readonly handoffMessageId?: string;
	readonly createdAtMs: number;
};

export type AgentHandoffMessage = {
	readonly messageId: string;
	readonly commentId: string;
	readonly docId: string;
	readonly author: string;
	readonly quote: string;
	readonly deleted: boolean;
	readonly text: string;
	readonly xmlPayload: string;
	readonly createdAtMs: number;
};

export type PeerPresence = {
	readonly clientId: string;
	readonly name: string;
	readonly actorKind: ActorKind;
	readonly role: DocumentRole;
	readonly cursorUtf16: number;
	readonly selectionEndUtf16: number;
	readonly updatedAtMs: number;
};

export type DiffLine = {
	readonly kind: "context" | "add" | "remove";
	readonly text: string;
};

export type MarkdownDocState = {
	readonly docId: string;
	readonly title: string;
	readonly clientId: string;
	readonly clientName: string;
	readonly role: DocumentRole;
	readonly doc: ArticulatedDoc;
	readonly revisions: readonly MarkdownRevision[];
	readonly comments: readonly InlineComment[];
	readonly handoffMessages: readonly AgentHandoffMessage[];
	readonly presence: Readonly<Record<string, PeerPresence>>;
	readonly online: boolean;
	readonly offlineQueue: readonly ArticulatedOp[];
	readonly composing: boolean;
	readonly deferredRemoteOps: readonly ArticulatedOp[];
	readonly focused: boolean;
	readonly needsFocusReconcile: boolean;
};

const MAX_HANDOFF_QUOTE_UTF16 = 2000;

function escapeXml(raw: string): string {
	return raw
		.replaceAll("&", "&amp;")
		.replaceAll("<", "&lt;")
		.replaceAll(">", "&gt;")
		.replaceAll('"', "&quot;");
}

function evaluateComment(doc: ArticulatedDoc, comment: InlineComment): InlineComment {
	const placed = placeOf(doc, comment.anchor);
	if (placed.kind === "unknown") {
		return {
			...comment,
			status: "stale",
			staleReason: "unknown_lineage",
			currentQuote: "",
			currentRange: undefined,
		};
	}
	if (placed.kind === "deleted") {
		return {
			...comment,
			status: "stale",
			staleReason: "deleted",
			currentQuote: "",
			currentRange: undefined,
		};
	}
	const text = docText(doc);
	const currentQuote = text.slice(placed.from, placed.to);
	const origLen = comment.originalQuote.length;
	const splitTooFar = origLen > 0 && currentQuote.length > Math.max(origLen * 4 + 64, 256);
	if (currentQuote.length === 0) {
		return {
			...comment,
			status: "stale",
			staleReason: "deleted",
			currentQuote: "",
			currentRange: undefined,
		};
	}
	if (splitTooFar) {
		return {
			...comment,
			status: "stale",
			staleReason: "split",
			currentQuote,
			currentRange: { from: placed.from, to: placed.to },
		};
	}
	return {
		...comment,
		status: "active",
		staleReason: undefined,
		currentQuote,
		currentRange: { from: placed.from, to: placed.to },
	};
}

function refreshComments(doc: ArticulatedDoc, comments: readonly InlineComment[]): readonly InlineComment[] {
	return comments.map((c) => evaluateComment(doc, c));
}

function appendRevision(
	revisions: readonly MarkdownRevision[],
	text: string,
	author: string,
	actorKind: ActorKind,
	summary: string,
	timestampMs: number,
	restoredFromRev?: number,
): readonly MarkdownRevision[] {
	const nextRev = revisions.length + 1;
	const entry: MarkdownRevision =
		restoredFromRev !== undefined
			? { rev: nextRev, text, author, actorKind, summary, timestampMs, restoredFromRev }
			: { rev: nextRev, text, author, actorKind, summary, timestampMs };
	return [...revisions, entry];
}

export function createMarkdownDocState(opts: {
	readonly docId: string;
	readonly title: string;
	readonly initialText: string;
	readonly clientId: string;
	readonly clientName: string;
	readonly role?: DocumentRole;
	readonly nowMs?: number;
}): MarkdownDocState {
	const nowMs = opts.nowMs ?? Date.now();
	const doc = createArticulatedDoc(opts.initialText, "seed", "main");
	return {
		docId: opts.docId,
		title: opts.title,
		clientId: opts.clientId,
		clientName: opts.clientName,
		role: opts.role ?? "editor",
		doc,
		revisions: [
			{
				rev: 1,
				text: docText(doc),
				author: "seed",
				actorKind: "human",
				summary: "Initial version",
				timestampMs: nowMs,
			},
		],
		comments: [],
		handoffMessages: [],
		presence: {},
		online: true,
		offlineQueue: [],
		composing: false,
		deferredRemoteOps: [],
		focused: false,
		needsFocusReconcile: false,
	};
}

export function applyLocalTextEdit(
	state: MarkdownDocState,
	nextText: string,
	nowMs = Date.now(),
): { readonly state: MarkdownDocState; readonly outboundOps: readonly ArticulatedOp[]; readonly blocked: boolean } {
	if (state.role === "readonly") {
		return { state, outboundOps: [], blocked: true };
	}
	const diff = diffTextToArticulatedOps(state.doc, nextText, state.clientId, "human");
	if (diff.ops.length === 0) {
		return { state, outboundOps: [], blocked: false };
	}
	const nextRevisions = appendRevision(
		state.revisions,
		docText(diff.doc),
		state.clientName,
		"human",
		`Edit by ${state.clientName}`,
		nowMs,
	);
	const nextComments = refreshComments(diff.doc, state.comments);
	const nextState: MarkdownDocState = {
		...state,
		doc: diff.doc,
		revisions: nextRevisions,
		comments: nextComments,
		offlineQueue: state.online ? state.offlineQueue : [...state.offlineQueue, ...diff.ops],
	};
	return { state: nextState, outboundOps: state.online ? diff.ops : [], blocked: false };
}

export function applyAgentMarkdownEdits(
	state: MarkdownDocState,
	edits: readonly AgentTextEdit[],
	agentId: string,
	nowMs = Date.now(),
): { readonly ok: true; readonly state: MarkdownDocState; readonly outboundOps: readonly ArticulatedOp[] } | { readonly ok: false; readonly error: string } {
	const applied = applyAgentEdits(state.doc, edits, agentId);
	if (!applied.ok) return applied;
	if (applied.ops.length === 0) return { ok: true, state, outboundOps: [] };
	const nextRevisions = appendRevision(
		state.revisions,
		docText(applied.doc),
		agentId,
		"agent",
		`Agent edit (${agentId})`,
		nowMs,
	);
	const nextState: MarkdownDocState = {
		...state,
		doc: applied.doc,
		revisions: nextRevisions,
		comments: refreshComments(applied.doc, state.comments),
		offlineQueue: state.online ? state.offlineQueue : [...state.offlineQueue, ...applied.ops],
	};
	return { ok: true, state: nextState, outboundOps: state.online ? applied.ops : [] };
}

export function applyRemoteOp(
	state: MarkdownDocState,
	op: ArticulatedOp,
	nowMs = Date.now(),
	restoredFromRev?: number,
): MarkdownDocState {
	if (state.composing) {
		if (state.deferredRemoteOps.some((d) => d.opId === op.opId) || state.doc.knownOpIds.has(op.opId)) {
			return state;
		}
		return {
			...state,
			deferredRemoteOps: [...state.deferredRemoteOps, op],
		};
	}
	const res = applyArticulatedOp(state.doc, op);
	if (!res.applied && !res.buffered) return state;
	if (!res.changed) {
		return { ...state, doc: res.doc };
	}
	const summary =
		restoredFromRev !== undefined
			? `Restored r${restoredFromRev} (${op.author})`
			: `Remote edit (${op.author})`;
	const nextRevisions = appendRevision(
		state.revisions,
		docText(res.doc),
		op.author,
		op.actorKind,
		summary,
		nowMs,
		restoredFromRev,
	);
	return {
		...state,
		doc: res.doc,
		revisions: nextRevisions,
		comments: refreshComments(res.doc, state.comments),
		needsFocusReconcile: state.focused ? state.needsFocusReconcile : true,
	};
}

export function setCompositionState(state: MarkdownDocState, composing: boolean, nowMs = Date.now()): MarkdownDocState {
	if (composing) {
		return { ...state, composing: true };
	}
	let working: MarkdownDocState = { ...state, composing: false, deferredRemoteOps: [] };
	for (const op of state.deferredRemoteOps) {
		working = applyRemoteOp(working, op, nowMs);
	}
	return working;
}

export function setFocusState(state: MarkdownDocState, focused: boolean): MarkdownDocState {
	return {
		...state,
		focused,
		needsFocusReconcile: focused ? false : state.needsFocusReconcile,
	};
}

export function setDocumentRole(state: MarkdownDocState, role: DocumentRole): MarkdownDocState {
	return { ...state, role };
}

export function setOnlineState(
	state: MarkdownDocState,
	online: boolean,
): { readonly state: MarkdownDocState; readonly flushedOps: readonly ArticulatedOp[] } {
	if (!online) {
		return { state: { ...state, online: false }, flushedOps: [] };
	}
	const flushed = state.offlineQueue;
	return {
		state: { ...state, online: true, offlineQueue: [] },
		flushedOps: flushed,
	};
}

export function restoreRevision(
	state: MarkdownDocState,
	targetRev: number,
	nowMs = Date.now(),
): { readonly state: MarkdownDocState; readonly outboundOps: readonly ArticulatedOp[]; readonly blocked: boolean } {
	if (state.role === "readonly") {
		return { state, outboundOps: [], blocked: true };
	}
	const target = state.revisions.find((r) => r.rev === targetRev);
	if (!target) {
		return { state, outboundOps: [], blocked: false };
	}
	const diff = diffTextToArticulatedOps(state.doc, target.text, state.clientId, "human");
	const nextRevisions = appendRevision(
		state.revisions,
		docText(diff.doc),
		state.clientName,
		"human",
		`Restored r${targetRev}`,
		nowMs,
		targetRev,
	);
	const nextState: MarkdownDocState = {
		...state,
		doc: diff.doc,
		revisions: nextRevisions,
		comments: refreshComments(diff.doc, state.comments),
		offlineQueue: state.online ? state.offlineQueue : [...state.offlineQueue, ...diff.ops],
	};
	return { state: nextState, outboundOps: state.online ? diff.ops : [], blocked: false };
}

export function addInlineComment(
	state: MarkdownDocState,
	opts: { readonly id: string; readonly fromUtf16: number; readonly toUtf16: number; readonly body: string; readonly author?: string; readonly nowMs?: number },
): { readonly state: MarkdownDocState; readonly comment: InlineComment | null } {
	const anchor = anchorOf(state.doc, opts.fromUtf16, opts.toUtf16);
	if (!anchor) return { state, comment: null };
	const quote = docText(state.doc).slice(opts.fromUtf16, opts.toUtf16);
	const rawComment: InlineComment = {
		id: opts.id,
		author: opts.author ?? state.clientName,
		body: opts.body.trim(),
		anchor,
		originalQuote: quote,
		status: "active",
		currentQuote: quote,
		currentRange: { from: opts.fromUtf16, to: opts.toUtf16 },
		createdAtMs: opts.nowMs ?? Date.now(),
	};
	const evaluated = evaluateComment(state.doc, rawComment);
	if (state.comments.some((c) => c.id === evaluated.id)) {
		return { state, comment: evaluated };
	}
	return {
		state: {
			...state,
			comments: [...state.comments, evaluated],
		},
		comment: evaluated,
	};
}

export function applyRemoteComment(state: MarkdownDocState, comment: InlineComment): MarkdownDocState {
	if (state.comments.some((c) => c.id === comment.id)) return state;
	return {
		...state,
		comments: [...state.comments, evaluateComment(state.doc, comment)],
	};
}

export function handoffCommentToAgent(
	state: MarkdownDocState,
	commentId: string,
	nowMs = Date.now(),
): { readonly state: MarkdownDocState; readonly message: AgentHandoffMessage | null; readonly created: boolean } {
	const comment = state.comments.find((c) => c.id === commentId);
	if (!comment) return { state, message: null, created: false };

	const existing = state.handoffMessages.find((m) => m.commentId === commentId);
	if (existing) {
		return { state, message: existing, created: false };
	}

	const deleted = comment.status === "stale" && comment.staleReason === "deleted";
	const quote = deleted ? "" : comment.currentQuote.slice(0, MAX_HANDOFF_QUOTE_UTF16);
	const messageId = `handoff:${state.docId}:${comment.id}`;
	const xmlPayload = deleted
		? `<document-comments document="${escapeXml(state.docId)}" name="${escapeXml(state.title)}"><comment deleted="true"><text>${escapeXml(comment.body)}</text></comment></document-comments>`
		: `<document-comments document="${escapeXml(state.docId)}" name="${escapeXml(state.title)}"><comment><quote>${escapeXml(quote)}</quote><text>${escapeXml(comment.body)}</text></comment></document-comments>`;

	const message: AgentHandoffMessage = {
		messageId,
		commentId: comment.id,
		docId: state.docId,
		author: comment.author,
		quote,
		deleted,
		text: comment.body,
		xmlPayload,
		createdAtMs: nowMs,
	};

	const nextComments = state.comments.map((c) =>
		c.id === comment.id ? { ...c, handoffMessageId: messageId } : c,
	);
	return {
		state: {
			...state,
			comments: nextComments,
			handoffMessages: [...state.handoffMessages, message],
		},
		message,
		created: true,
	};
}

export function applyRemoteHandoff(state: MarkdownDocState, message: AgentHandoffMessage): MarkdownDocState {
	if (state.handoffMessages.some((m) => m.commentId === message.commentId || m.messageId === message.messageId)) {
		return state;
	}
	const nextComments = state.comments.map((c) =>
		c.id === message.commentId ? { ...c, handoffMessageId: message.messageId } : c,
	);
	return {
		...state,
		comments: nextComments,
		handoffMessages: [...state.handoffMessages, message],
	};
}

export function upsertPeerPresence(state: MarkdownDocState, peer: PeerPresence): MarkdownDocState {
	if (peer.clientId === state.clientId) return state;
	return {
		...state,
		presence: {
			...state.presence,
			[peer.clientId]: peer,
		},
	};
}

export function diffRevisions(leftText: string, rightText: string): readonly DiffLine[] {
	const left = leftText.split("\n");
	const right = rightText.split("\n");
	const out: DiffLine[] = [];
	const maxLen = Math.max(left.length, right.length);
	for (let i = 0; i < maxLen; i++) {
		const a = left[i];
		const b = right[i];
		if (a === b && a !== undefined) {
			out.push({ kind: "context", text: a });
		} else {
			if (a !== undefined) out.push({ kind: "remove", text: a });
			if (b !== undefined) out.push({ kind: "add", text: b });
		}
	}
	return out;
}
