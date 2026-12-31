import { readStoredBearerToken } from "../frame/model.ts";

export type SessionStatus = "active" | "archived" | "removed";

export type SessionPlacement = {
	readonly workspaceId: string;
	readonly folderPath: string;
	readonly machine: string;
	readonly isPrivate: boolean;
};

export type SessionRecord = {
	readonly id: string;
	readonly kind: string;
	readonly thingId: string;
	readonly name: string;
	readonly status: SessionStatus;
	readonly ownerId: string;
	readonly placement: SessionPlacement;
	readonly model?: string;
	readonly accountId?: string;
	readonly activeBranchId: string;
	readonly activeEpoch: number;
	readonly forkedFromSessionId?: string;
	readonly forkedAtSeq?: number;
	readonly inFlightTurnId?: string;
	readonly createdAtMs: number;
	readonly updatedAtMs: number;
	readonly accessVersion: number;
};

export type HistoryEntry = {
	readonly seq: number;
	readonly entryId: string;
	readonly sessionId: string;
	readonly branchId: string;
	readonly turnId?: string;
	readonly epoch: number;
	readonly role: string;
	readonly content: string;
	readonly model?: string;
	readonly submitId?: string;
	readonly createdAtMs: number;
};

export type HistoryPage = {
	readonly sessionId: string;
	readonly branchId: string;
	readonly entries: readonly HistoryEntry[];
	readonly totalEntries: number;
	readonly hasMore: boolean;
	readonly nextBeforeSeq?: number;
};

export type QueuedPrompt = {
	readonly queueId: string;
	readonly sessionId: string;
	readonly submitId: string;
	readonly authorId: string;
	readonly prompt: string;
	readonly resolvedPrompt: string;
	readonly modelOverride?: string;
	readonly enqueuedAtMs: number;
	readonly status: string;
};

export type AgentDemand = {
	readonly sessionId: string;
	readonly activeTurns: number;
	readonly queuedPrompts: number;
	readonly activeSubscribers: number;
	readonly activeHolds: number;
	readonly workerRunning: boolean;
	readonly activeEpoch: number;
};

export type ConversationView = {
	readonly session: SessionRecord;
	readonly recentHistory: HistoryPage;
	readonly queue: readonly QueuedPrompt[];
	readonly demand: AgentDemand;
};

export type SessionWsEvent =
	| {
			readonly type: "first-page";
			readonly openTsMs: number;
			readonly firstPageTsMs: number;
			readonly session: SessionRecord;
			readonly page: HistoryPage;
			readonly demand: AgentDemand;
	  }
	| { readonly type: "history-appended"; readonly sessionId: string; readonly entry: HistoryEntry }
	| { readonly type: "queue-updated"; readonly sessionId: string; readonly queue: readonly QueuedPrompt[] }
	| { readonly type: "session-updated"; readonly session: SessionRecord }
	| { readonly type: "access-revoked"; readonly sessionId: string; readonly reason: string; readonly accessVersion: number }
	| { readonly type: "session-removed"; readonly sessionId: string }
	| { readonly type: "apply-coordinated"; readonly sessionId: string; readonly generation: number; readonly newEpoch: number }
	| {
			readonly type: "stream-part";
			readonly sessionId: string;
			readonly turnId: string;
			readonly partSeq: number;
			readonly kind: string;
			readonly text: string;
			readonly done: boolean;
	  };

async function sessionFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
	const token = readStoredBearerToken();
	const headers: Record<string, string> = {
		"Content-Type": "application/json",
		...(init.headers as Record<string, string> | undefined),
	};
	if (token) {
		headers.Authorization = `Bearer ${token}`;
	}
	const res = await fetch(path, { ...init, headers });
	const data = (await res.json()) as T & { error?: string; message?: string };
	if (!res.ok) {
		throw new Error(data.message ?? data.error ?? `HTTP ${res.status}`);
	}
	return data;
}

export async function listSessions(): Promise<readonly SessionRecord[]> {
	const res = await sessionFetch<{ readonly sessions: readonly SessionRecord[] }>("/_ultron-roam/sessions");
	return res.sessions;
}

export async function createSession(input: {
	readonly name: string;
	readonly folderPath?: string;
	readonly model?: string;
	readonly isPrivate?: boolean;
}): Promise<SessionRecord> {
	const res = await sessionFetch<{ readonly session: SessionRecord }>("/_ultron-roam/sessions", {
		method: "POST",
		body: JSON.stringify(input),
	});
	return res.session;
}

export async function getSessionView(sessionId: string): Promise<ConversationView> {
	return sessionFetch<ConversationView>(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}`);
}

export async function submitSessionPrompt(
	sessionId: string,
	input: {
		readonly prompt: string;
		readonly submitId?: string;
		readonly model?: string;
		readonly providerUrl?: string;
	},
): Promise<{ readonly turnId: string; readonly queued: boolean; readonly status: string }> {
	return sessionFetch(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/submit`, {
		method: "POST",
		body: JSON.stringify(input),
	});
}

export async function forkSession(sessionId: string, name?: string): Promise<SessionRecord> {
	const res = await sessionFetch<{ readonly session: SessionRecord }>(
		`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/fork`,
		{ method: "POST", body: JSON.stringify(name ? { name } : {}) },
	);
	return res.session;
}

export async function renameSession(sessionId: string, name: string): Promise<SessionRecord> {
	const res = await sessionFetch<{ readonly session: SessionRecord }>(
		`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/rename`,
		{ method: "POST", body: JSON.stringify({ name }) },
	);
	return res.session;
}

export async function archiveSession(sessionId: string): Promise<SessionRecord> {
	const res = await sessionFetch<{ readonly session: SessionRecord }>(
		`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/archive`,
		{ method: "POST", body: "{}" },
	);
	return res.session;
}

export async function moveSession(
	sessionId: string,
	input: { readonly folderPath?: string; readonly isPrivate?: boolean },
): Promise<SessionRecord> {
	const res = await sessionFetch<{ readonly session: SessionRecord }>(
		`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/move`,
		{ method: "POST", body: JSON.stringify(input) },
	);
	return res.session;
}

export async function applySessionPluginChange(
	sessionId: string,
): Promise<{ readonly sessionId: string; readonly oldEpoch: number; readonly newEpoch: number; readonly generation: number }> {
	return sessionFetch(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/apply`, {
		method: "POST",
		body: "{}",
	});
}

export async function cancelSessionTurn(
	sessionId: string,
	reason = "user_stop",
): Promise<{ readonly cancelledTurnId: string | null }> {
	return sessionFetch(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/cancel`, {
		method: "POST",
		body: JSON.stringify({ reason }),
	});
}

export async function getSessionHistory(
	sessionId: string,
	opts?: { readonly beforeSeq?: number; readonly limit?: number },
): Promise<HistoryPage> {
	const qs = new URLSearchParams();
	if (opts?.beforeSeq !== undefined) qs.set("beforeSeq", String(opts.beforeSeq));
	if (opts?.limit !== undefined) qs.set("limit", String(opts.limit));
	const suffix = qs.toString() ? `?${qs.toString()}` : "";
	return sessionFetch<HistoryPage>(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/history${suffix}`);
}

export async function removeSession(
	sessionId: string,
): Promise<{ readonly sessionId: string; readonly workerStopped: boolean; readonly holdsReleased: number }> {
	return sessionFetch(`/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/remove`, {
		method: "POST",
		body: "{}",
	});
}

export function openSessionWebSocket(
	sessionId: string,
	handlers: {
		readonly onEvent: (ev: SessionWsEvent) => void;
		readonly onStatus?: (status: "connecting" | "connected" | "closed") => void;
		readonly onError?: (err: unknown) => void;
		readonly afterPartSeq?: number;
	},
): () => void {
	const token = readStoredBearerToken();
	const scheme = window.location.protocol === "https:" ? "wss:" : "ws:";
	const qs = handlers.afterPartSeq && handlers.afterPartSeq > 0 ? `?afterPartSeq=${handlers.afterPartSeq}` : "";
	const wsUrl = `${scheme}//${window.location.host}/_ultron-roam/sessions/${encodeURIComponent(sessionId)}/ws${qs}`;
	const protocols = token ? ["pi.sessions.v1", `pi.token.${token}`] : ["pi.sessions.v1"];
	handlers.onStatus?.("connecting");
	const ws = new WebSocket(wsUrl, protocols);
	ws.addEventListener("open", () => handlers.onStatus?.("connected"));
	ws.addEventListener("close", () => handlers.onStatus?.("closed"));
	ws.onmessage = (msg) => {
		if (typeof msg.data !== "string") return;
		try {
			handlers.onEvent(JSON.parse(msg.data) as SessionWsEvent);
		} catch (err) {
			handlers.onError?.(err);
		}
	};
	return () => {
		ws.close();
	};
}
