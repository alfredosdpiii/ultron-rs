export type QueueMode = "follow-up" | "steer";

export type DraftRecord = {
	readonly key: string;
	readonly text: string;
	readonly updatedAtMs: number;
	readonly version: number;
};

export type AttachmentItem = {
	readonly id: string;
	readonly name: string;
	readonly mimeType: string;
	readonly sizeBytes: number;
	readonly uploadRef?: string;
	readonly status: "pending" | "uploading" | "uploaded" | "error";
	readonly error?: string;
};

export type QueuedComposerItem = {
	readonly clientId: string;
	readonly text: string;
	readonly mode: QueueMode;
	readonly attachments: readonly AttachmentItem[];
	readonly enqueuedAtMs: number;
};

export type CompletionItem = {
	readonly trigger: "/" | "@";
	readonly id: string;
	readonly label: string;
	readonly insertText: string;
};

export type ComposerSlotExtension = {
	readonly id: string;
	readonly pluginId: string;
	readonly label: string;
	readonly actionText?: string;
};

export type ComposerState = {
	readonly sessionId: string;
	readonly branchId: string;
	readonly text: string;
	readonly draftVersion: number;
	readonly isComposing: boolean;
	readonly mobileKeyboardInsetPx: number;
	readonly attachments: readonly AttachmentItem[];
	readonly queue: readonly QueuedComposerItem[];
	readonly sentClientIds: ReadonlySet<string>;
	readonly isStreaming: boolean;
	readonly lastFailedPrompt: string | null;
	readonly lastError: string | null;
};

export function draftKey(sessionId: string, branchId = "main"): string {
	return `roam.draft.${sessionId}.${branchId}`;
}

export function reconcileStaleDraft(local: DraftRecord, incoming: DraftRecord): DraftRecord {
	if (local.key !== incoming.key) return local;
	if (incoming.version > local.version) return incoming;
	if (incoming.version < local.version) return local;
	return incoming.updatedAtMs > local.updatedAtMs ? incoming : local;
}

export function loadPersistedDraft(storage: Pick<Storage, "getItem"> | undefined, key: string): DraftRecord | null {
	if (!storage) return null;
	try {
		const raw = storage.getItem(key);
		if (!raw) return null;
		const parsed = JSON.parse(raw) as Partial<DraftRecord>;
		if (typeof parsed.text !== "string") return null;
		return {
			key,
			text: parsed.text,
			updatedAtMs: typeof parsed.updatedAtMs === "number" ? parsed.updatedAtMs : 0,
			version: typeof parsed.version === "number" ? parsed.version : 1,
		};
	} catch {
		return null;
	}
}

export function savePersistedDraft(storage: Pick<Storage, "setItem"> | undefined, record: DraftRecord): boolean {
	if (!storage) return false;
	try {
		storage.setItem(record.key, JSON.stringify(record));
		return true;
	} catch {
		return false;
	}
}

export function createComposerState(sessionId: string, branchId = "main", initialText = ""): ComposerState {
	return {
		sessionId,
		branchId,
		text: initialText,
		draftVersion: 1,
		isComposing: false,
		mobileKeyboardInsetPx: 0,
		attachments: [],
		queue: [],
		sentClientIds: new Set<string>(),
		isStreaming: false,
		lastFailedPrompt: null,
		lastError: null,
	};
}

export function shouldSubmitOnKeyDown(ev: {
	readonly key: string;
	readonly shiftKey?: boolean;
	readonly ctrlKey?: boolean;
	readonly metaKey?: boolean;
	readonly isComposing?: boolean;
	readonly keyCode?: number;
	readonly composerIsComposing?: boolean;
}): boolean {
	if (ev.isComposing || ev.composerIsComposing || ev.keyCode === 229) return false;
	if (ev.key !== "Enter") return false;
	if (ev.shiftKey) return false;
	return true;
}

export function computeMobileKeyboardInset(
	windowInnerHeight: number,
	visualViewportHeight: number,
	visualViewportOffsetTop = 0,
): number {
	const inset = Math.round(windowInnerHeight - visualViewportHeight - visualViewportOffsetTop);
	return inset > 40 ? inset : 0;
}

export function acceptClientSend(
	state: ComposerState,
	clientId: string,
): { readonly accepted: boolean; readonly state: ComposerState } {
	if (!clientId || state.sentClientIds.has(clientId)) {
		return { accepted: false, state };
	}
	const nextIds = new Set(state.sentClientIds);
	nextIds.add(clientId);
	return { accepted: true, state: { ...state, sentClientIds: nextIds } };
}

export function enqueueComposerItem(
	state: ComposerState,
	item: Omit<QueuedComposerItem, "enqueuedAtMs">,
	nowMs = Date.now(),
): ComposerState {
	if (state.queue.some((q) => q.clientId === item.clientId)) return state;
	const full: QueuedComposerItem = { ...item, enqueuedAtMs: nowMs };
	if (item.mode === "steer") {
		const steerCount = state.queue.filter((q) => q.mode === "steer").length;
		return {
			...state,
			queue: [...state.queue.slice(0, steerCount), full, ...state.queue.slice(steerCount)],
		};
	}
	return { ...state, queue: [...state.queue, full] };
}

export function popNextComposerItem(
	state: ComposerState,
): { readonly item: QueuedComposerItem | null; readonly state: ComposerState } {
	if (state.queue.length === 0) return { item: null, state };
	const [first, ...rest] = state.queue;
	return { item: first, state: { ...state, queue: rest } };
}

export function addAttachment(state: ComposerState, item: AttachmentItem): ComposerState {
	if (state.attachments.some((a) => a.id === item.id)) return state;
	return { ...state, attachments: [...state.attachments, item] };
}

export function updateAttachment(
	state: ComposerState,
	id: string,
	patch: Partial<Pick<AttachmentItem, "status" | "uploadRef" | "error">>,
): ComposerState {
	return {
		...state,
		attachments: state.attachments.map((a) => (a.id === id ? { ...a, ...patch } : a)),
	};
}

export function filterCompletions(query: string, catalog: readonly CompletionItem[]): readonly CompletionItem[] {
	const match = /(?:^|\s)([/@])([a-zA-Z0-9._-]*)$/.exec(query);
	if (!match) return [];
	const trigger = match[1] as "/" | "@";
	const needle = match[2].toLowerCase();
	return catalog.filter(
		(item) =>
			item.trigger === trigger &&
			(needle === "" || item.label.toLowerCase().includes(needle) || item.id.toLowerCase().includes(needle)),
	);
}

export function formatPromptWithAttachments(body: string, attachments: readonly AttachmentItem[]): string {
	if (attachments.length === 0) return body;
	const refs = attachments.map((a) => `[attachment:${a.name}:${a.uploadRef ?? a.id}]`).join(" ");
	return `${body}\n${refs}`.trim();
}

export const DEFAULT_COMPLETIONS: readonly CompletionItem[] = [
	{ trigger: "/", id: "stop", label: "/stop — Stop active turn", insertText: "/stop " },
	{ trigger: "/", id: "retry", label: "/retry — Retry last failed turn", insertText: "/retry " },
	{ trigger: "/", id: "branch", label: "/branch — Fork or switch branch", insertText: "/branch " },
	{ trigger: "/", id: "info", label: "/info — Toggle Session Info", insertText: "/info " },
	{ trigger: "@", id: "files", label: "@files — Attach workspace file", insertText: "@files/" },
	{ trigger: "@", id: "docs", label: "@docs — Reference documentation", insertText: "@docs/" },
];
