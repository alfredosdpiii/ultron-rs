import { readStoredBearerToken } from "../frame/model.ts";

export type TurnState = "idle" | "streaming" | "waiting_tool" | "cancelled" | "completed" | "failed";
export type QueuedInputKind = "steering" | "follow_up";

export type OutputRef = {
	readonly digest: string;
	readonly byteLen: number;
	readonly contentType: string;
	readonly preview: string;
};

export type ToolCallOutcome =
	| { readonly status: "succeeded"; readonly output: unknown; readonly outputRef?: OutputRef; readonly durationMs: number }
	| { readonly status: "denied"; readonly reason: string }
	| { readonly status: "validation_failed"; readonly errors: readonly string[] }
	| { readonly status: "timed_out"; readonly deadlineMs: number }
	| { readonly status: "cancelled"; readonly reason: string }
	| { readonly status: "ambiguous_side_effect"; readonly callId: string; readonly reason: string }
	| { readonly status: "failed"; readonly error: string };

export type TurnUsage = {
	readonly inputTokens: number;
	readonly outputTokens: number;
	readonly cacheReadTokens: number;
	readonly cacheWriteTokens: number;
};

export type TurnPart =
	| { readonly kind: "text_delta"; readonly turn_id: string; readonly seq: number; readonly text: string }
	| { readonly kind: "thinking_delta"; readonly turn_id: string; readonly seq: number; readonly text: string }
	| { readonly kind: "tool_call"; readonly turn_id: string; readonly seq: number; readonly call_id: string; readonly tool_name: string; readonly arguments: unknown }
	| { readonly kind: "tool_result"; readonly turn_id: string; readonly seq: number; readonly call_id: string; readonly tool_name: string; readonly outcome: ToolCallOutcome }
	| { readonly kind: "usage"; readonly turn_id: string; readonly seq: number; readonly usage: TurnUsage }
	| { readonly kind: "stop_reason"; readonly turn_id: string; readonly seq: number; readonly reason: string }
	| { readonly kind: "error"; readonly turn_id: string; readonly seq: number; readonly message: string }
	| { readonly kind: "compaction"; readonly entry_id: string; readonly summary: string; readonly compacted_entry_count: number }
	| { readonly kind: "image_attachment"; readonly turn_id: string; readonly seq: number; readonly attachment: unknown };

export type TurnProvenance = {
	readonly turnId: string;
	readonly sessionId: string;
	readonly workerEpoch: number;
	readonly provider: string;
	readonly model: string;
	readonly startedAtMs: number;
	readonly firstProviderByteMs?: number;
	readonly firstWsPartMs?: number;
	readonly completedAtMs?: number;
	readonly parentEntryId?: string;
	readonly state: TurnState;
};

export type QueuedTurnInput = {
	readonly id: string;
	readonly kind: QueuedInputKind;
	readonly text: string;
	readonly enqueuedAtMs: number;
	readonly drained: boolean;
};

export type CompactionMarker = {
	readonly entryId: string;
	readonly summary: string;
	readonly compactedEntryCount: number;
	readonly createdAtMs: number;
};

export type ToolDefinition = {
	readonly name: string;
	readonly namespace: string;
	readonly description: string;
	readonly requiredRole: string;
	readonly hasExternalSideEffect: boolean;
	readonly defaultTimeoutMs: number;
};

export type TurnTranscriptSnapshot = {
	readonly sessionId: string;
	readonly workerEpoch: number;
	readonly activeState: TurnState;
	readonly activeTurnId?: string;
	readonly turns: readonly TurnProvenance[];
	readonly parts: readonly TurnPart[];
	readonly queuedInputs: readonly QueuedTurnInput[];
	readonly compactions: readonly CompactionMarker[];
	readonly usageTotal: TurnUsage;
	readonly postCancelWritesRejected: number;
	readonly staleEpochWritesRejected: number;
};

export type HarnessStateResponse = {
	readonly ok: true;
	readonly snapshot: TurnTranscriptSnapshot;
	readonly tools: readonly ToolDefinition[];
};

export type HarnessStreamMessage =
	| { readonly event: "snapshot"; readonly snapshot: TurnTranscriptSnapshot; readonly tools: readonly ToolDefinition[] }
	| { readonly event: "turn_started"; readonly session_id: string; readonly turn_id: string; readonly worker_epoch: number; readonly started_at_ms: number }
	| { readonly event: "part"; readonly session_id: string; readonly turn_id: string; readonly worker_epoch: number; readonly emitted_at_ms: number; readonly first_provider_byte_ms?: number; readonly part: TurnPart }
	| { readonly event: "turn_finished"; readonly session_id: string; readonly turn_id: string; readonly worker_epoch: number; readonly state: TurnState; readonly completed_at_ms: number }
	| { readonly event: "worker_restarted"; readonly session_id: string; readonly worker_epoch: number; readonly recovered_ambiguous_calls: readonly string[] }
	| { readonly event: "queue_updated"; readonly session_id: string; readonly queued_inputs: readonly QueuedTurnInput[] }
	| { readonly event: "compacted"; readonly session_id: string; readonly marker: CompactionMarker };

function authHeaders(tokenOverride?: string | null): HeadersInit {
	const token = tokenOverride ?? readStoredBearerToken();
	const headers: Record<string, string> = { "Content-Type": "application/json" };
	if (token) headers.Authorization = `Bearer ${token}`;
	return headers;
}

async function requestJson<T>(url: string, init: RequestInit): Promise<T> {
	const res = await fetch(url, init);
	const payload = (await res.json()) as { ok?: boolean; message?: string } & T;
	if (!res.ok) {
		throw new Error(payload.message ?? `HTTP ${res.status}`);
	}
	return payload;
}

export function fetchHarnessState(sessionId: string, token?: string | null): Promise<HarnessStateResponse> {
	return requestJson<HarnessStateResponse>(
		`/_ultron-roam/harness/state?sessionId=${encodeURIComponent(sessionId)}`,
		{ method: "GET", headers: authHeaders(token) },
	);
}

export function startHarnessTurn(params: {
	readonly sessionId: string;
	readonly providerUrl: string;
	readonly model?: string;
	readonly prompt: string;
	readonly asyncMode?: boolean;
	readonly token?: string | null;
}): Promise<{ readonly ok: true; readonly snapshot?: TurnTranscriptSnapshot; readonly accepted?: boolean }> {
	return requestJson("/_ultron-roam/harness/turn", {
		method: "POST",
		headers: authHeaders(params.token),
		body: JSON.stringify({
			sessionId: params.sessionId,
			providerUrl: params.providerUrl,
			model: params.model ?? "fixture-stream-1",
			prompt: params.prompt,
			asyncMode: params.asyncMode ?? true,
		}),
	});
}

export function cancelHarnessTurn(params: {
	readonly sessionId: string;
	readonly reason?: string;
	readonly token?: string | null;
}): Promise<{ readonly ok: true; readonly cancelledTurnId: string | null; readonly snapshot: TurnTranscriptSnapshot }> {
	return requestJson("/_ultron-roam/harness/cancel", {
		method: "POST",
		headers: authHeaders(params.token),
		body: JSON.stringify({
			sessionId: params.sessionId,
			reason: params.reason ?? "cancelled from B/harness",
		}),
	});
}

export function enqueueHarnessInput(params: {
	readonly sessionId: string;
	readonly kind: QueuedInputKind;
	readonly text: string;
	readonly token?: string | null;
}): Promise<{ readonly ok: true; readonly item: QueuedTurnInput; readonly snapshot: TurnTranscriptSnapshot }> {
	return requestJson("/_ultron-roam/harness/queue", {
		method: "POST",
		headers: authHeaders(params.token),
		body: JSON.stringify({
			sessionId: params.sessionId,
			kind: params.kind,
			text: params.text,
		}),
	});
}

export function compactHarness(params: {
	readonly sessionId: string;
	readonly summary: string;
	readonly token?: string | null;
}): Promise<{ readonly ok: true; readonly marker: CompactionMarker; readonly snapshot: TurnTranscriptSnapshot }> {
	return requestJson("/_ultron-roam/harness/compact", {
		method: "POST",
		headers: authHeaders(params.token),
		body: JSON.stringify({
			sessionId: params.sessionId,
			summary: params.summary,
		}),
	});
}

export function restartHarnessWorker(params: {
	readonly sessionId: string;
	readonly token?: string | null;
}): Promise<{
	readonly ok: true;
	readonly workerEpoch: number;
	readonly recoveredAmbiguousCalls: readonly string[];
	readonly snapshot: TurnTranscriptSnapshot;
}> {
	return requestJson("/_ultron-roam/harness/restart-worker", {
		method: "POST",
		headers: authHeaders(params.token),
		body: JSON.stringify({ sessionId: params.sessionId }),
	});
}

export function connectHarnessWs(
	sessionId: string,
	token: string | null,
	onMessage: (msg: HarnessStreamMessage) => void,
	onStatus?: (status: "connecting" | "connected" | "closed") => void,
): () => void {
	const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
	const wsUrl = `${proto}//${window.location.host}/_ultron-roam/harness/ws?sessionId=${encodeURIComponent(sessionId)}`;
	const protocols = token ? ["pi.harness.v1", `pi.token.${token}`] : ["pi.harness.v1"];
	onStatus?.("connecting");
	const ws = new WebSocket(wsUrl, protocols);
	ws.onopen = () => onStatus?.("connected");
	ws.onclose = () => onStatus?.("closed");
	ws.onmessage = (ev) => {
		if (typeof ev.data !== "string") return;
		try {
			onMessage(JSON.parse(ev.data) as HarnessStreamMessage);
		} catch {
			// Ignore malformed frames
		}
	};
	return () => {
		ws.onopen = null;
		ws.onclose = null;
		ws.onmessage = null;
		if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
			ws.close();
		}
	};
}
