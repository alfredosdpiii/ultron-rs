import { isFromBoundFrame, parseWidgetFrameMessage } from "./bridge-message.ts";
import { tagPresenceMe } from "./presence.ts";
import { STATE_MODULE_CODE, makeStateMessage } from "./state-bridge.ts";
import {
	BRIDGE_CHANNEL,
	SEND_MAX,
	type DownloadPromptState,
	type ErrorReport,
	type FrameAnswer,
	type PresentPerson,
	type StateDeltaOp,
	type ViewMessage,
	type WidgetFrameMessage,
	type WidgetState,
} from "./types.ts";

export type FrameStatus = "loading" | "ready" | "revoked" | "error";

export type WidgetFrameCallbacks = {
	readonly getIframeWindow: () => Window | null | undefined;
	readonly onLoadUrl: (url: string | null) => void;
	readonly onStatus: (status: FrameStatus, errorText?: string | null) => void;
	readonly onDownloadPrompt: (prompt: DownloadPromptState | null) => void;
	readonly onReady?: (info: { readonly frameId: string; readonly readyMs: number; readonly hydratedMs: number }) => void;
	readonly onStateChange?: (state: WidgetState) => void;
	readonly onPresenceChange?: (people: readonly PresentPerson[]) => void;
	readonly onSend?: (payload: { readonly id: string; readonly json: string }) => void;
	readonly onErrorReport?: (report: ErrorReport) => void;
	readonly onRevoked?: () => void;
};

export type WidgetFrameConfig = {
	readonly widgetId: string;
	readonly version: number;
	readonly principal: string;
	readonly displayName: string;
	readonly framerOrigin?: string;
};

type LoadTokenResponse = {
	readonly loadUrl: string;
	readonly version: number;
};

function makeFrameId(): string {
	return `wf-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

async function fetchWidgetJson<T>(url: string, init?: RequestInit): Promise<T> {
	const res = await fetch(url, init);
	if (res.status === 403) {
		throw new Error("FORBIDDEN_403");
	}
	if (!res.ok) {
		throw new Error(`HTTP ${res.status}`);
	}
	return (await res.json()) as T;
}

export class WidgetFrameController {
	readonly frameId: string;
	private readonly config: WidgetFrameConfig;
	private readonly cb: WidgetFrameCallbacks;
	private readonly openStartedAt: number;
	private readonly pendingAsks = new Map<string, (answer: FrameAnswer) => void>();
	private alive = true;
	private readyAt: number | null = null;
	private readyFired = false;
	private pollTimer: ReturnType<typeof setInterval> | undefined;
	private stopListening: (() => void) | undefined;

	constructor(config: WidgetFrameConfig, cb: WidgetFrameCallbacks) {
		this.frameId = makeFrameId();
		this.config = config;
		this.cb = cb;
		this.openStartedAt = performance.now();
	}

	private headers(): Record<string, string> {
		return {
			"Content-Type": "application/json",
			"x-roam-principal": this.config.principal,
		};
	}

	private encodedId(): string {
		return encodeURIComponent(this.config.widgetId);
	}

	post(message: ViewMessage): void {
		const win = this.cb.getIframeWindow();
		if (win) {
			win.postMessage(message, "*");
		}
	}

	private readonly abortController = new AbortController();

	start(): void {
		window.addEventListener("message", (event: MessageEvent) => { if (event.origin !== "null" && event.origin !== window.location.origin) return; this.handleMessage(event); }, { signal: this.abortController.signal });
		window.addEventListener("pagehide", () => this.dispose(), { signal: this.abortController.signal });
		this.stopListening = () => this.abortController.abort();
		void this.boot();
		this.pollTimer = setInterval(() => {
			if (!this.alive || this.readyAt === null) return;
			void this.syncStateAndPresence();
			void this.pollAsks();
		}, 150);
	}

	dispose(): void {
		this.alive = false;
		if (this.pollTimer !== undefined) {
			clearInterval(this.pollTimer);
			this.pollTimer = undefined;
		}
		if (this.stopListening !== undefined) {
			this.stopListening();
			this.stopListening = undefined;
		}
		for (const [askId, settle] of this.pendingAsks) {
			settle({ id: askId, ok: false, error: "frame closed" });
		}
		this.pendingAsks.clear();
		void this.closeRemoteFrame();
	}

	private async closeRemoteFrame(): Promise<void> {
		try {
			await fetch(`/_ultron-roam/widgets/frames/${this.encodedId()}`, {
				method: "POST",
				keepalive: true,
				headers: this.headers(),
				body: JSON.stringify({
					action: "close",
					frameId: this.frameId,
					principal: this.config.principal,
				}),
			});
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}

	private handleForbidden(err: unknown): boolean {
		if (err instanceof Error && err.message === "FORBIDDEN_403") {
			this.cb.onStatus("revoked", null);
			this.cb.onLoadUrl(null);
			this.cb.onRevoked?.();
			return true;
		}
		return false;
	}

	private async boot(): Promise<void> {
		try {
			const tokenRes = await fetchWidgetJson<LoadTokenResponse>("/_ultron-roam/widgets/load-token", {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({
					widgetId: this.config.widgetId,
					version: this.config.version,
					principal: this.config.principal,
					framer: this.config.framerOrigin,
				}),
			});
			if (!this.alive) return;
			await fetchWidgetJson(`/_ultron-roam/widgets/frames/${this.encodedId()}`, {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({
					action: "open",
					frameId: this.frameId,
					version: tokenRes.version,
					principal: this.config.principal,
					name: this.config.displayName,
					width: 640,
					height: 420,
					visible: true,
				}),
			});
			if (!this.alive) return;
			this.cb.onLoadUrl(tokenRes.loadUrl);
		} catch (err) {
			if (!this.alive) return;
			if (!this.handleForbidden(err)) {
				this.cb.onStatus("error", err instanceof Error ? err.message : "Failed to load widget");
			}
		}
	}

	private async syncStateAndPresence(): Promise<void> {
		try {
			const id = this.encodedId();
			const [stateRes, presRes] = await Promise.all([
				fetchWidgetJson<WidgetState>(`/_ultron-roam/widgets/state/${id}`, {
					headers: { "x-roam-principal": this.config.principal },
				}),
				fetchWidgetJson<{ readonly people: readonly Omit<PresentPerson, "me">[] }>(
					`/_ultron-roam/widgets/presence/${id}`,
					{ headers: { "x-roam-principal": this.config.principal } },
				),
			]);
			if (!this.alive) return;
			this.post(makeStateMessage(stateRes));
			this.cb.onStateChange?.(stateRes);
			const tagged = tagPresenceMe(presRes.people, this.frameId);
			this.post({ channel: BRIDGE_CHANNEL, kind: "presence", people: tagged });
			this.cb.onPresenceChange?.(tagged);

			if (this.readyAt !== null && !this.readyFired) {
				this.readyFired = true;
				this.cb.onReady?.({
					frameId: this.frameId,
					readyMs: this.readyAt - this.openStartedAt,
					hydratedMs: performance.now() - this.openStartedAt,
				});
			}
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}

	private async pollAsks(): Promise<void> {
		try {
			const res = await fetchWidgetJson<{ readonly asks: readonly { readonly id: string; readonly code: string }[] }>(
				`/_ultron-roam/widgets/run/${this.encodedId()}`,
				{
					method: "POST",
					headers: this.headers(),
					body: JSON.stringify({ action: "poll", frameId: this.frameId, principal: this.config.principal }),
				},
			);
			if (!this.alive) return;
			for (const ask of res.asks) {
				this.post({ channel: BRIDGE_CHANNEL, kind: "run", id: ask.id, code: ask.code });
			}
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}

	handleMessage(event: MessageEvent): void {
		if (!this.alive) return;
		if (!isFromBoundFrame(this.cb.getIframeWindow(), event.source)) return;
		const msg = parseWidgetFrameMessage(event.data);
		if (!msg) return;
		this.dispatchMessage(msg);
	}

	dispatchMessage(msg: WidgetFrameMessage): void {
		switch (msg.kind) {
			case "ready":
				this.readyAt = performance.now();
				this.cb.onStatus("ready", null);
				this.post({ channel: BRIDGE_CHANNEL, kind: "state-module", code: STATE_MODULE_CODE });
				void this.syncStateAndPresence();
				return;
			case "change":
				void this.applyStateChange(msg.id, msg.ops);
				return;
			case "presence-set":
				void this.pushPresence(msg.json);
				return;
			case "send":
				void this.forwardSend(msg.id, msg.json);
				return;
			case "download":
				this.cb.onDownloadPrompt({ id: msg.id, name: msg.name, file: msg.file, bytes: msg.file.size });
				return;
			case "error":
				this.cb.onErrorReport?.(msg.report);
				void this.reportError(msg.report);
				return;
			case "answer":
				void this.forwardAnswer(msg.answer);
				return;
		}
	}

	private async applyStateChange(id: string, ops: readonly StateDeltaOp[]): Promise<void> {
		try {
			const updated = await fetchWidgetJson<WidgetState>(`/_ultron-roam/widgets/state/${this.encodedId()}`, {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({ ops, principal: this.config.principal }),
			});
			if (!this.alive) return;
			this.post({ channel: BRIDGE_CHANNEL, kind: "changed", id, ok: true, revision: updated.revision });
			this.post(makeStateMessage(updated));
			this.cb.onStateChange?.(updated);
		} catch (err) {
			if (!this.alive) return;
			this.handleForbidden(err);
			this.post({
				channel: BRIDGE_CHANNEL,
				kind: "changed",
				id,
				ok: false,
				error: err instanceof Error ? err.message : "state change refused",
			});
		}
	}

	private async pushPresence(json: string): Promise<void> {
		try {
			const res = await fetchWidgetJson<{ readonly people: readonly Omit<PresentPerson, "me">[] }>(
				`/_ultron-roam/widgets/presence/${this.encodedId()}`,
				{
					method: "POST",
					headers: this.headers(),
					body: JSON.stringify({
						frameId: this.frameId,
						principal: this.config.principal,
						name: this.config.displayName,
						visible: document.visibilityState !== "hidden",
						json,
					}),
				},
			);
			if (!this.alive) return;
			const tagged = tagPresenceMe(res.people, this.frameId);
			this.post({ channel: BRIDGE_CHANNEL, kind: "presence", people: tagged });
			this.cb.onPresenceChange?.(tagged);
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}

	private async forwardSend(id: string, json: string): Promise<void> {
		if (json.length > SEND_MAX) {
			this.post({ channel: BRIDGE_CHANNEL, kind: "sent", id, ok: false, error: `Payload exceeds SEND_MAX (${SEND_MAX})` });
			return;
		}
		try {
			await fetchWidgetJson(`/_ultron-roam/widgets/send/${this.encodedId()}`, {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({ id, frameId: this.frameId, principal: this.config.principal, json }),
			});
			if (!this.alive) return;
			this.post({ channel: BRIDGE_CHANNEL, kind: "sent", id, ok: true });
			this.cb.onSend?.({ id, json });
		} catch (err) {
			if (!this.alive) return;
			this.post({
				channel: BRIDGE_CHANNEL,
				kind: "sent",
				id,
				ok: false,
				error: err instanceof Error ? err.message : "send failed",
			});
		}
	}

	private async reportError(report: ErrorReport): Promise<void> {
		try {
			await fetchWidgetJson(`/_ultron-roam/widgets/errors/${this.encodedId()}`, {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({
					version: this.config.version,
					principal: this.config.principal,
					reports: [report],
				}),
			});
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}

	private async forwardAnswer(answer: FrameAnswer): Promise<void> {
		const settle = this.pendingAsks.get(answer.id);
		if (settle) {
			this.pendingAsks.delete(answer.id);
			settle(answer);
		}
		try {
			await fetchWidgetJson(`/_ultron-roam/widgets/run/${this.encodedId()}`, {
				method: "POST",
				headers: this.headers(),
				body: JSON.stringify({
					action: "answer",
					frameId: this.frameId,
					principal: this.config.principal,
					askId: answer.id,
					ok: answer.ok,
					json: answer.ok ? answer.json : undefined,
					error: answer.ok ? undefined : answer.error,
				}),
			});
		} catch (err) {
			if (this.alive) this.handleForbidden(err);
		}
	}
}
