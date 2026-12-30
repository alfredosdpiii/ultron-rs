import {
	type ChordFrame,
	PROTOCOL_VERSION,
	type WirePart,
	decodeFrame,
	encodeFrame,
	openPartJson,
} from "@ultron/roam/v1";
import type { BaseBundleMeta, ConnectionState } from "@ultron/roam/v1/web";

export const CHORD_SUBPROTOCOL = "pi.chord.v6";
const CLIENT_INCARNATION = "01950000-0000-7000-8000-000000000099";

export type WebSocketLike = {
	binaryType: string;
	readonly readyState: number;
	readonly protocol?: string;
	onopen: ((event: unknown) => void) | null;
	onmessage: ((event: { readonly data?: unknown }) => void) | null;
	onclose: ((event: unknown) => void) | null;
	send: (data: Uint8Array) => void;
	close: (code?: number, reason?: string) => void;
};

export type ChordClientOptions = {
	readonly wsUrl?: string;
	readonly baseMetaUrl?: string;
	readonly expectedGeneration?: number;
	readonly fixtureFingerprint?: string;
	readonly createSocket?: (url: string, protocols: string[]) => WebSocketLike;
	readonly fetchImpl?: typeof fetch;
	readonly reconnectDelayMs?: number;
	readonly onError?: (error: Error) => void;
};

export type GenerationCheckResult =
	| { readonly ok: true; readonly meta: BaseBundleMeta }
	| { readonly ok: false; readonly error: string };

type TopicRecord = {
	readonly topic: string;
	readonly holdId: number;
	readonly listeners: Set<(payload: unknown) => void>;
};

export type ChordBrowserClient = {
	readonly connect: () => void;
	readonly disconnect: () => void;
	readonly state: () => ConnectionState;
	readonly generation: () => number;
	readonly activeSubscriptionCount: () => number;
	readonly subscribe: (topic: string, onUpdate: (payload: unknown) => void) => () => void;
	readonly onStateChange: (listener: (state: ConnectionState, activeSubs: number, generation: number) => void) => () => void;
	readonly checkGeneration: () => Promise<GenerationCheckResult>;
	readonly dispose: () => void;
};

function sendWireFrame(socket: WebSocketLike | undefined, frame: ChordFrame): void {
	if (!socket || socket.readyState !== 1) return;
	socket.send(encodeFrame(frame));
}

const TEXT_ENCODER = new TextEncoder();

function buildHoldFrame(holdId: number, topic: string, fingerprint: string): ChordFrame {
	return {
		message: {
			kind: "hold",
			hold: holdId,
			type: "pi.fixture.status",
			version: 1,
			fingerprint,
			params: { codec: "plain", bytes: TEXT_ENCODER.encode(JSON.stringify({ topic })) },
			address: { kind: "remote", params: {} },
		},
	};
}

class ChordClientRuntime {
	readonly wsUrl: string;
	readonly baseMetaUrl: string;
	readonly createSocket: (url: string, protocols: string[]) => WebSocketLike;
	readonly fetchImpl: typeof fetch;
	readonly reconnectDelayMs: number;
	readonly onError?: (error: Error) => void;

	expectedGen: number;
	fixtureFingerprint: string;
	connState: ConnectionState = "disconnected";
	socket: WebSocketLike | undefined;
	helloDone = false;
	nextHoldId = 1;
	disposed = false;
	reconnectTimer: ReturnType<typeof setTimeout> | undefined;

	readonly topics = new Map<string, TopicRecord>();
	readonly holdsById = new Map<number, TopicRecord>();
	readonly stateListeners = new Set<(state: ConnectionState, activeSubs: number, generation: number) => void>();

	constructor(options: ChordClientOptions) {
		const fallbackWs =
			typeof globalThis.location === "undefined"
				? "ws://127.0.0.1/chord"
				: `${globalThis.location.protocol === "https:" ? "wss:" : "ws:"}//${globalThis.location.host}/chord`;
		this.wsUrl = options.wsUrl ?? fallbackWs;
		this.baseMetaUrl = options.baseMetaUrl ?? "/_chord/web/base";
		this.createSocket = options.createSocket ?? ((url, protocols) => new WebSocket(url, protocols) as WebSocketLike);
		this.fetchImpl = options.fetchImpl ?? globalThis.fetch;
		this.reconnectDelayMs = options.reconnectDelayMs ?? 300;
		this.onError = options.onError;
		this.expectedGen = options.expectedGeneration ?? 1;
		this.fixtureFingerprint = options.fixtureFingerprint || "0".repeat(16);
	}

	activeSubscriptionCount(): number {
		let count = 0;
		for (const rec of this.topics.values()) count += rec.listeners.size;
		return count;
	}

	notify(): void {
		const count = this.activeSubscriptionCount();
		for (const cb of this.stateListeners) cb(this.connState, count, this.expectedGen);
	}

	setState(next: ConnectionState): void {
		this.connState = next;
		this.notify();
	}

	sendAllHolds(): void {
		if (!this.helloDone) return;
		for (const rec of this.topics.values()) {
			sendWireFrame(this.socket, buildHoldFrame(rec.holdId, rec.topic, this.fixtureFingerprint));
		}
	}

	dispatchInbound(bytes: Uint8Array): void {
		const msg = decodeFrame(bytes).message;
		if (msg.kind === "hello") {
			this.helloDone = true;
			this.setState("connected");
			this.sendAllHolds();
			return;
		}
		if (msg.kind !== "bound" && msg.kind !== "state") return;
		for (const entry of msg.holds) {
			const rec = this.holdsById.get(entry.hold);
			if (!rec) continue;
			const first = entry.members[0] as { readonly value?: WirePart } | undefined;
			const val = first?.value ? openPartJson(first.value) : null;
			for (const cb of rec.listeners) cb(val);
		}
	}

	async checkGeneration(): Promise<GenerationCheckResult> {
		if (!this.fetchImpl) return { ok: false, error: "fetch unavailable" };
		try {
			const res = await this.fetchImpl(this.baseMetaUrl, { cache: "no-store" });
			if (!res.ok) return { ok: false, error: `HTTP ${res.status}` };
			const meta = (await res.json()) as BaseBundleMeta;
			if (typeof meta.generation === "number" && meta.generation !== this.expectedGen) {
				this.expectedGen = meta.generation;
				this.setState("outdated");
			}
			return { ok: true, meta };
		} catch (err) {
			const error = err instanceof Error ? err : new Error(String(err));
			this.onError?.(error);
			return { ok: false, error: error.message };
		}
	}

	teardownSocket(manual: boolean): void {
		if (this.reconnectTimer !== undefined) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = undefined;
		}
		this.helloDone = false;
		const prev = this.socket;
		this.socket = undefined;
		prev?.close(1000, manual ? "manual-disconnect" : "dispose");
		this.setState("disconnected");
	}

	scheduleReconnect(): void {
		this.setState("reconnecting");
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = undefined;
			void this.checkGeneration().then(() => {
				if (!this.disposed && this.connState !== "outdated") this.connect();
			});
		}, this.reconnectDelayMs);
	}

	connect(): void {
		if (this.disposed || this.socket) return;
		this.setState("connecting");
		const ws = this.createSocket(this.wsUrl, [CHORD_SUBPROTOCOL]);
		ws.binaryType = "arraybuffer";
		this.socket = ws;

		ws.onopen = () => {
			if (this.socket !== ws) return;
			sendWireFrame(ws, {
				message: {
					kind: "hello",
					protocol: PROTOCOL_VERSION,
					incarnation: CLIENT_INCARNATION,
					calls: 16,
				},
			});
		};

		ws.onmessage = (event) => {
			const raw = event.data;
			const bytes = raw instanceof ArrayBuffer ? new Uint8Array(raw) : raw instanceof Uint8Array ? raw : null;
			if (bytes) this.dispatchInbound(bytes);
		};

		ws.onclose = () => {
			if (this.socket !== ws) return;
			this.socket = undefined;
			this.helloDone = false;
			if (!this.disposed && this.connState !== "outdated") this.scheduleReconnect();
		};
	}

	subscribe(topic: string, onUpdate: (payload: unknown) => void): () => void {
		let rec = this.topics.get(topic);
		if (!rec) {
			rec = { topic, holdId: this.nextHoldId++, listeners: new Set() };
			this.topics.set(topic, rec);
			this.holdsById.set(rec.holdId, rec);
			if (this.helloDone) sendWireFrame(this.socket, buildHoldFrame(rec.holdId, topic, this.fixtureFingerprint));
		}
		rec.listeners.add(onUpdate);
		this.notify();

		let active = true;
		return () => {
			if (!active) return;
			active = false;
			const current = this.topics.get(topic);
			if (!current) return;
			current.listeners.delete(onUpdate);
			if (current.listeners.size === 0) {
				this.topics.delete(topic);
				this.holdsById.delete(current.holdId);
				if (this.helloDone) sendWireFrame(this.socket, { message: { kind: "release", hold: current.holdId } });
			}
			this.notify();
		};
	}

	dispose(): void {
		this.disposed = true;
		if (this.helloDone) {
			for (const rec of this.topics.values()) {
				sendWireFrame(this.socket, { message: { kind: "release", hold: rec.holdId } });
			}
		}
		this.topics.clear();
		this.holdsById.clear();
		this.teardownSocket(false);
		this.stateListeners.clear();
	}
}

export function createChordBrowserClient(options: ChordClientOptions = {}): ChordBrowserClient {
	const runtime = new ChordClientRuntime(options);
	return {
		connect: () => runtime.connect(),
		disconnect: () => runtime.teardownSocket(true),
		state: () => runtime.connState,
		generation: () => runtime.expectedGen,
		activeSubscriptionCount: () => runtime.activeSubscriptionCount(),
		subscribe: (topic, onUpdate) => runtime.subscribe(topic, onUpdate),
		onStateChange: (listener) => {
			runtime.stateListeners.add(listener);
			return () => {
				runtime.stateListeners.delete(listener);
			};
		},
		checkGeneration: () => runtime.checkGeneration(),
		dispose: () => runtime.dispose(),
	};
}
