import type { KeybindingsLayerMap, ResolvedKeybindings } from "./layers.ts";

export const BEARER_STORAGE_KEY = "roam:bearer-token";
const SYNC_CHANNEL_NAME = "roam:preferences-sync";
const SYNC_STORAGE_EVENT_KEY = "roam:preferences-sync-ping";

export type PreferenceRecordDto = {
	readonly personId: string;
	readonly namespace: string;
	readonly key: string;
	readonly schemaVersion: number;
	readonly revision: number;
	readonly value: unknown;
	readonly updatedAtMs: number;
};

export type BindingsSnapshot = {
	readonly personId: string;
	readonly role: string;
	readonly personalRevision: number;
	readonly keybindingsJsonRevision: number;
	readonly keybindingsJsonRaw: string;
	readonly personal: KeybindingsLayerMap;
	readonly keybindingsJson: KeybindingsLayerMap;
	readonly resolved: ResolvedKeybindings;
};

export type SyncSaveResult<T> =
	| { readonly ok: true; readonly data: T }
	| { readonly ok: false; readonly status: number; readonly error: string; readonly conflictCurrent?: number };

export function readAndScrubBearerToken(): string | null {
	const href = globalThis.location?.href;
	if (href) {
		const url = new URL(href);
		const fromQuery = url.searchParams.get("ultron-roam-token");
		if (fromQuery) {
			globalThis.sessionStorage?.setItem(BEARER_STORAGE_KEY, fromQuery);
			url.searchParams.delete("ultron-roam-token");
			globalThis.history?.replaceState(null, "", url.pathname + url.search + url.hash);
			return fromQuery;
		}
	}
	return (
		globalThis.sessionStorage?.getItem(BEARER_STORAGE_KEY) ??
		globalThis.localStorage?.getItem(BEARER_STORAGE_KEY) ??
		globalThis.sessionStorage?.getItem("roam.bearer.token") ??
		globalThis.localStorage?.getItem("ultron.roam.token") ??
		null
	);
}

async function parseJsonObject<T>(res: Response): Promise<Partial<T>> {
	const ct = res.headers.get("content-type") ?? "";
	if (!ct.includes("application/json")) return {};
	const text = await res.text();
	if (!text.trim()) return {};
	return JSON.parse(text) as Partial<T>;
}

export class PreferencesSyncClient {
	private token: string | null;
	private readonly fetchImpl: typeof fetch;
	private readonly channel: BroadcastChannel | null;
	private readonly listeners = new Set<() => void>();
	private readonly storageHandler: (ev: StorageEvent) => void;

	constructor(opts?: { readonly token?: string | null; readonly fetchImpl?: typeof fetch }) {
		this.token = opts?.token !== undefined ? opts.token : readAndScrubBearerToken();
		this.fetchImpl = opts?.fetchImpl ?? globalThis.fetch.bind(globalThis);
		this.channel = typeof BroadcastChannel !== "undefined" ? new BroadcastChannel(SYNC_CHANNEL_NAME) : null;
		if (this.channel) {
			this.channel.onmessage = () => {
				for (const listener of this.listeners) listener();
			};
		}
		this.storageHandler = (ev: StorageEvent) => {
			if (ev.key === SYNC_STORAGE_EVENT_KEY) {
				for (const listener of this.listeners) listener();
			}
		};
		globalThis.addEventListener?.("storage", this.storageHandler);
	}

	setToken(token: string | null): void {
		this.token = token;
		if (token) globalThis.sessionStorage?.setItem(BEARER_STORAGE_KEY, token);
		else globalThis.sessionStorage?.removeItem(BEARER_STORAGE_KEY);
	}

	hasToken(): boolean {
		return Boolean(this.token);
	}

	subscribeCrossTab(listener: () => void): () => void {
		this.listeners.add(listener);
		return () => this.listeners.delete(listener);
	}

	broadcastChange(): void {
		this.channel?.postMessage({ type: "preferences-updated", at: Date.now() });
		globalThis.localStorage?.setItem(SYNC_STORAGE_EVENT_KEY, String(Date.now()));
	}

	dispose(): void {
		this.channel?.close();
		globalThis.removeEventListener?.("storage", this.storageHandler);
		this.listeners.clear();
	}

	private authHeaders(withJson = false): Record<string, string> {
		const headers: Record<string, string> = {};
		if (this.token) headers.Authorization = `Bearer ${this.token}`;
		if (withJson) headers["Content-Type"] = "application/json";
		return headers;
	}

	async loadPreferences(): Promise<SyncSaveResult<readonly PreferenceRecordDto[]>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/preferences", {
			headers: this.authHeaders(),
			cache: "no-store",
		});
		const body = await parseJsonObject<{ preferences: PreferenceRecordDto[]; message: string }>(res);
		if (!res.ok) return { ok: false, status: res.status, error: body.message ?? `HTTP ${res.status}` };
		return { ok: true, data: body.preferences ?? [] };
	}

	async savePreference(
		namespace: string,
		key: string,
		value: unknown,
		expectedRevision?: number,
	): Promise<SyncSaveResult<PreferenceRecordDto>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/preferences", {
			method: "PUT",
			headers: this.authHeaders(true),
			body: JSON.stringify({ namespace, key, value, expectedRevision }),
		});
		const body = await parseJsonObject<{ record: PreferenceRecordDto; message: string; current: number }>(res);
		if (!res.ok) {
			return {
				ok: false,
				status: res.status,
				error: body.message ?? `HTTP ${res.status}`,
				conflictCurrent: body.current,
			};
		}
		this.broadcastChange();
		return { ok: true, data: body.record as PreferenceRecordDto };
	}

	async loadBindings(): Promise<SyncSaveResult<BindingsSnapshot>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/commands/bindings", {
			headers: this.authHeaders(),
			cache: "no-store",
		});
		const body = await parseJsonObject<BindingsSnapshot & { message: string }>(res);
		if (!res.ok) return { ok: false, status: res.status, error: body.message ?? `HTTP ${res.status}` };
		return { ok: true, data: body as BindingsSnapshot };
	}

	async savePersonalBindings(
		changes: KeybindingsLayerMap,
		expectedRevision?: number,
	): Promise<SyncSaveResult<{ personalRevision: number; personal: KeybindingsLayerMap }>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/commands/bindings", {
			method: "PUT",
			headers: this.authHeaders(true),
			body: JSON.stringify({ changes, expectedRevision }),
		});
		const body = await parseJsonObject<{
			personalRevision: number;
			personal: KeybindingsLayerMap;
			message: string;
			current: number;
		}>(res);
		if (res.status === 409 && typeof body.current === "number") {
			const retry = await this.fetchImpl("/_ultron-roam/commands/bindings", {
				method: "PUT",
				headers: this.authHeaders(true),
				body: JSON.stringify({ changes, expectedRevision: body.current }),
			});
			const retryBody = await parseJsonObject<{
				personalRevision: number;
				personal: KeybindingsLayerMap;
				message: string;
			}>(retry);
			if (retry.ok) {
				this.broadcastChange();
				return {
					ok: true,
					data: {
						personalRevision: retryBody.personalRevision ?? body.current + 1,
						personal: retryBody.personal ?? changes,
					},
				};
			}
			return { ok: false, status: retry.status, error: retryBody.message ?? `HTTP ${retry.status}` };
		}
		if (!res.ok) return { ok: false, status: res.status, error: body.message ?? `HTTP ${res.status}` };
		this.broadcastChange();
		return {
			ok: true,
			data: { personalRevision: body.personalRevision ?? 1, personal: body.personal ?? changes },
		};
	}

	async saveKeybindingsJson(
		raw: string,
		expectedRevision?: number,
	): Promise<SyncSaveResult<{ keybindingsJsonRevision: number; keybindingsJson: KeybindingsLayerMap }>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/commands/keybindings-json", {
			method: "PUT",
			headers: this.authHeaders(true),
			body: JSON.stringify({ raw, expectedRevision }),
		});
		const body = await parseJsonObject<{
			keybindingsJsonRevision: number;
			keybindingsJson: KeybindingsLayerMap;
			message: string;
			current: number;
		}>(res);
		if (!res.ok) {
			return {
				ok: false,
				status: res.status,
				error: body.message ?? `HTTP ${res.status}`,
				conflictCurrent: body.current,
			};
		}
		this.broadcastChange();
		return {
			ok: true,
			data: {
				keybindingsJsonRevision: body.keybindingsJsonRevision ?? 1,
				keybindingsJson: body.keybindingsJson ?? {},
			},
		};
	}

	async resetBindings(commandId?: string): Promise<SyncSaveResult<{ reset: boolean }>> {
		if (!this.token) return { ok: false, status: 401, error: "not signed in" };
		const res = await this.fetchImpl("/_ultron-roam/commands/reset", {
			method: "POST",
			headers: this.authHeaders(true),
			body: JSON.stringify({ commandId: commandId ?? null }),
		});
		if (!res.ok) return { ok: false, status: res.status, error: `HTTP ${res.status}` };
		this.broadcastChange();
		return { ok: true, data: { reset: true } };
	}
}
