import type { HistoryEntry, HistoryPage } from "../sessions/api.ts";

export type ParticipantRole = "owner" | "admin" | "editor" | "viewer" | "none";

export type ToolCard = {
	readonly callId: string;
	readonly name: string;
	readonly status: "running" | "done" | "error";
	readonly inputPreview: string;
	readonly outputPreview?: string;
};

export type UsageSummary = {
	readonly inputTokens: number;
	readonly outputTokens: number;
	readonly estimatedCostUsd: number;
};

export type StreamPartPayload = {
	readonly sessionId: string;
	readonly turnId: string;
	readonly partSeq: number;
	readonly kind: "text_delta" | "usage" | "tool_call" | "tool_result" | "error" | "stop" | string;
	readonly text: string;
	readonly done: boolean;
};

export type ActiveStreamTurn = {
	readonly turnId: string;
	readonly lastPartSeq: number;
	readonly seenPartSeqs: ReadonlySet<number>;
	readonly bufferedParts: Readonly<Record<number, StreamPartPayload>>;
	readonly text: string;
	readonly tools: readonly ToolCard[];
	readonly usage: UsageSummary | null;
	readonly error: string | null;
	readonly done: boolean;
};

export type ScrollAnchorState = {
	readonly pinnedToBottom: boolean;
	readonly anchorEntryId: string | null;
	readonly anchorOffsetPx: number;
	readonly scrollTop: number;
	readonly savedPositions: Readonly<Record<string, number>>;
};

export type VirtualWindow = {
	readonly startIndex: number;
	readonly endIndex: number;
	readonly topSpacerPx: number;
	readonly bottomSpacerPx: number;
	readonly totalHeightPx: number;
};

export type TranscriptState = {
	readonly sessionId: string;
	readonly branchId: string;
	readonly entries: readonly HistoryEntry[];
	readonly totalEntries: number;
	readonly hasMore: boolean;
	readonly nextBeforeSeq?: number;
	readonly activeTurn: ActiveStreamTurn | null;
	readonly lastCommittedSeq: number;
	readonly scroll: ScrollAnchorState;
	readonly highlightedEntryId: string | null;
	readonly disconnected: boolean;
	readonly errorBanner: string | null;
};

export type RawSessionDebugData = {
	readonly sessionId: string;
	readonly model: string;
	readonly effectivePrompt: string;
	readonly contextTokensUsed: number;
	readonly contextWindowMax: number;
	readonly compactionCount: number;
	readonly tools: readonly string[];
	readonly branches: readonly string[];
	readonly traceEntries: readonly string[];
	readonly envSecrets?: Readonly<Record<string, string>>;
};

export type SessionInfoView = {
	readonly sessionId: string;
	readonly model: string;
	readonly role: ParticipantRole;
	readonly debugVisible: boolean;
	readonly redacted: boolean;
	readonly branches: readonly string[];
	readonly effectivePrompt?: string;
	readonly contextTokensUsed?: number;
	readonly contextWindowMax?: number;
	readonly compactionCount?: number;
	readonly tools?: readonly string[];
	readonly traceEntries?: readonly string[];
};

const REPLY_ROLE = "assistant";

const SECRET_PATTERNS: readonly RegExp[] = [
	/\b(?:sk|pk|rk|ak|ghp|gho|xoxb|xoxp|pat)-[A-Za-z0-9_-]{8,}\b/g,
	/\bBearer\s+[A-Za-z0-9._-]{8,}\b/gi,
	/\b(?:api[_-]?key|secret|token|password|passwd|auth)\s*[:=]\s*[^\s,;]+/gi,
];

export function redactSensitiveText(input: string): string {
	let out = input;
	for (const pattern of SECRET_PATTERNS) {
		out = out.replace(pattern, "[REDACTED]");
	}
	return out;
}

export function canViewDebug(role: ParticipantRole): boolean {
	return role === "owner" || role === "admin" || role === "editor";
}

export function buildSessionInfo(raw: RawSessionDebugData, role: ParticipantRole): SessionInfoView {
	if (!canViewDebug(role)) {
		return {
			sessionId: raw.sessionId,
			model: raw.model,
			role,
			debugVisible: false,
			redacted: true,
			branches: raw.branches,
		};
	}
	return {
		sessionId: raw.sessionId,
		model: raw.model,
		role,
		debugVisible: true,
		redacted: true,
		branches: raw.branches,
		effectivePrompt: redactSensitiveText(raw.effectivePrompt),
		contextTokensUsed: raw.contextTokensUsed,
		contextWindowMax: raw.contextWindowMax,
		compactionCount: raw.compactionCount,
		tools: raw.tools,
		traceEntries: raw.traceEntries.map(redactSensitiveText),
	};
}

export function createTranscriptState(sessionId: string, branchId = "main"): TranscriptState {
	return {
		sessionId,
		branchId,
		entries: [],
		totalEntries: 0,
		hasMore: false,
		activeTurn: null,
		lastCommittedSeq: 0,
		scroll: {
			pinnedToBottom: true,
			anchorEntryId: null,
			anchorOffsetPx: 0,
			scrollTop: 0,
			savedPositions: {},
		},
		highlightedEntryId: null,
		disconnected: false,
		errorBanner: null,
	};
}

export function computeVirtualWindow(
	totalCount: number,
	scrollTop: number,
	viewportHeight: number,
	rowHeight: number,
	overscan = 6,
): VirtualWindow {
	if (totalCount <= 0 || rowHeight <= 0) {
		return { startIndex: 0, endIndex: 0, topSpacerPx: 0, bottomSpacerPx: 0, totalHeightPx: 0 };
	}
	const safeScroll = Math.max(0, scrollTop);
	const visibleRows = Math.max(1, Math.ceil(Math.max(1, viewportHeight) / rowHeight));
	const firstVisible = Math.floor(safeScroll / rowHeight);
	const startIndex = Math.max(0, firstVisible - overscan);
	const endIndex = Math.min(totalCount, firstVisible + visibleRows + overscan);
	return {
		startIndex,
		endIndex,
		topSpacerPx: startIndex * rowHeight,
		bottomSpacerPx: Math.max(0, (totalCount - endIndex) * rowHeight),
		totalHeightPx: totalCount * rowHeight,
	};
}

export function preserveScrollAnchor(
	scroll: ScrollAnchorState,
	deltaAboveAnchorPx: number,
	newContentBottomPx: number,
	viewportHeight: number,
): ScrollAnchorState {
	if (scroll.pinnedToBottom) {
		return { ...scroll, scrollTop: Math.max(0, newContentBottomPx - viewportHeight) };
	}
	return { ...scroll, scrollTop: Math.max(0, scroll.scrollTop + deltaAboveAnchorPx) };
}

export function setScrollPosition(
	state: TranscriptState,
	scrollTop: number,
	scrollHeight: number,
	viewportHeight: number,
	anchorEntryId: string | null,
	bottomThresholdPx = 24,
): TranscriptState {
	const distanceFromBottom = Math.max(0, scrollHeight - (scrollTop + viewportHeight));
	const pinnedToBottom = distanceFromBottom <= bottomThresholdPx;
	const key = `${state.sessionId}:${state.branchId}`;
	return {
		...state,
		scroll: {
			pinnedToBottom,
			anchorEntryId: pinnedToBottom ? null : anchorEntryId,
			anchorOffsetPx: pinnedToBottom ? 0 : scrollTop,
			scrollTop: Math.max(0, scrollTop),
			savedPositions: { ...state.scroll.savedPositions, [key]: Math.max(0, scrollTop) },
		},
	};
}

export function restoreScrollPosition(state: TranscriptState, sessionId: string, branchId: string): number {
	return state.scroll.savedPositions[`${sessionId}:${branchId}`] ?? 0;
}

function mergeEntriesBySeq(existing: readonly HistoryEntry[], incoming: readonly HistoryEntry[]): readonly HistoryEntry[] {
	const bySeq = new Map<number, HistoryEntry>();
	for (const e of existing) bySeq.set(e.seq, e);
	for (const e of incoming) bySeq.set(e.seq, e);
	return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

export function applyHistoryPage(
	state: TranscriptState,
	page: HistoryPage,
	opts?: { readonly prepend?: boolean; readonly rowHeight?: number },
): TranscriptState {
	const prevCount = state.entries.length;
	const entries = mergeEntriesBySeq(state.entries, page.entries);
	const addedAbove = opts?.prepend ? Math.max(0, entries.length - prevCount) : 0;
	const deltaPx = addedAbove * (opts?.rowHeight ?? 72);
	const lastCommittedSeq = entries.reduce((max, e) => Math.max(max, e.seq), state.lastCommittedSeq);
	const scroll =
		addedAbove > 0 && !state.scroll.pinnedToBottom
			? { ...state.scroll, scrollTop: state.scroll.scrollTop + deltaPx }
			: state.scroll;
	const activeTurn =
		state.activeTurn && entries.some((e) => e.turnId === state.activeTurn?.turnId && e.role === REPLY_ROLE)
			? null
			: state.activeTurn;
	return {
		...state,
		branchId: page.branchId || state.branchId,
		entries,
		totalEntries: Math.max(page.totalEntries, entries.length),
		hasMore: page.hasMore,
		nextBeforeSeq: page.nextBeforeSeq,
		lastCommittedSeq,
		activeTurn,
		scroll,
	};
}

export function applyHistoryAppended(state: TranscriptState, entry: HistoryEntry): TranscriptState {
	if (state.entries.some((e) => e.seq === entry.seq)) {
		return state;
	}
	const entries = mergeEntriesBySeq(state.entries, [entry]);
	const clearActive =
		state.activeTurn !== null && entry.role === REPLY_ROLE && entry.turnId === state.activeTurn.turnId;
	return {
		...state,
		entries,
		totalEntries: Math.max(state.totalEntries + 1, entries.length),
		lastCommittedSeq: Math.max(state.lastCommittedSeq, entry.seq),
		activeTurn: clearActive ? null : state.activeTurn,
	};
}

function parseUsageText(raw: string, fallback: UsageSummary | null): UsageSummary | null {
	try {
		const parsed = JSON.parse(raw) as { inputTokens?: number; outputTokens?: number };
		const inputTokens = parsed.inputTokens ?? 0;
		const outputTokens = parsed.outputTokens ?? 0;
		return {
			inputTokens,
			outputTokens,
			estimatedCostUsd: Number((inputTokens * 0.000003 + outputTokens * 0.000015).toFixed(6)),
		};
	} catch {
		return fallback;
	}
}

function applySinglePart(turn: ActiveStreamTurn, part: StreamPartPayload): ActiveStreamTurn {
	let text = turn.text;
	let usage = turn.usage;
	let tools = turn.tools;
	let error = turn.error;
	if (part.kind === "text_delta") {
		text += part.text;
	} else if (part.kind === "usage") {
		usage = parseUsageText(part.text, usage);
	} else if (part.kind === "tool_call") {
		tools = [...tools, { callId: `call-${part.partSeq}`, name: part.text || "tool", status: "running", inputPreview: "" }];
	} else if (part.kind === "tool_result" && tools.length > 0) {
		const last = tools[tools.length - 1];
		tools = [...tools.slice(0, -1), { ...last, status: "done", outputPreview: part.text }];
	} else if (part.kind === "error") {
		error = part.text || "Stream error";
	}
	return { ...turn, lastPartSeq: part.partSeq, text, usage, tools, error, done: turn.done || part.done };
}

export function applyStreamPart(state: TranscriptState, part: StreamPartPayload): TranscriptState {
	if (part.partSeq <= 0) return state;
	if (state.entries.some((e) => e.turnId === part.turnId && e.role === REPLY_ROLE)) {
		return state;
	}
	const base: ActiveStreamTurn =
		state.activeTurn && state.activeTurn.turnId === part.turnId
			? state.activeTurn
			: {
					turnId: part.turnId,
					lastPartSeq: 0,
					seenPartSeqs: new Set<number>(),
					bufferedParts: {},
					text: "",
					tools: [],
					usage: null,
					error: null,
					done: false,
				};

	if (base.seenPartSeqs.has(part.partSeq) || part.partSeq <= base.lastPartSeq) {
		return state;
	}

	const seen = new Set(base.seenPartSeqs);
	seen.add(part.partSeq);
	const buffered: Record<number, StreamPartPayload> = { ...base.bufferedParts, [part.partSeq]: part };
	let nextTurn: ActiveStreamTurn = { ...base, seenPartSeqs: seen, bufferedParts: buffered };

	while (Object.prototype.hasOwnProperty.call(buffered, nextTurn.lastPartSeq + 1)) {
		const nextSeq = nextTurn.lastPartSeq + 1;
		const ready = buffered[nextSeq];
		delete buffered[nextSeq];
		nextTurn = applySinglePart({ ...nextTurn, bufferedParts: { ...buffered } }, ready);
	}

	return {
		...state,
		activeTurn: nextTurn,
		errorBanner: nextTurn.error ?? state.errorBanner,
	};
}

export function applyReconnectResume(
	state: TranscriptState,
	missedEntries: readonly HistoryEntry[],
	missedParts: readonly StreamPartPayload[],
): TranscriptState {
	let next: TranscriptState = { ...state, disconnected: false };
	for (const entry of missedEntries) {
		next = applyHistoryAppended(next, entry);
	}
	for (const part of missedParts) {
		next = applyStreamPart(next, part);
	}
	return next;
}
