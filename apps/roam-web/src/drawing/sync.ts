import type { BoardOp, CursorInputKind, CursorPresence } from "./types.ts";

const STORAGE_PREFIX = "roam.canvas.ops.v1:";
const CHANNEL_PREFIX = "roam-canvas-chord-v1:";

export type BoardWireMessage =
	| { readonly type: "ops"; readonly senderId: string; readonly ops: readonly BoardOp[] }
	| { readonly type: "sync_request"; readonly senderId: string; readonly knownOpIds: readonly string[] }
	| {
			readonly type: "cursor";
			readonly senderId: string;
			readonly cursor: {
				readonly peerId: string;
				readonly x: number;
				readonly y: number;
				readonly color: string;
				readonly label: string;
				readonly kind: CursorInputKind;
				readonly sentAt?: number;
			};
	  }
	| { readonly type: "cursor_leave"; readonly senderId: string; readonly peerId: string };

export function loadPersistedOps(boardId: string): readonly BoardOp[] {
	if (typeof localStorage === "undefined") return [];
	try {
		const raw = localStorage.getItem(`${STORAGE_PREFIX}${boardId}`);
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		return Array.isArray(parsed) ? (parsed as BoardOp[]) : [];
	} catch {
		return [];
	}
}

export function persistBoardOps(boardId: string, ops: readonly BoardOp[]): void {
	if (typeof localStorage === "undefined") return;
	try {
		localStorage.setItem(`${STORAGE_PREFIX}${boardId}`, JSON.stringify(ops));
	} catch {
		return;
	}
}

export type BoardTransport = {
	readonly send: (msg: BoardWireMessage) => void;
	readonly close: () => void;
};

export function createBoardTransport(
	boardId: string,
	onMessage: (msg: BoardWireMessage) => void,
): BoardTransport {
	const channel = typeof BroadcastChannel !== "undefined" ? new BroadcastChannel(`${CHANNEL_PREFIX}${boardId}`) : null;
	if (channel) {
		channel.onmessage = (event: MessageEvent<BoardWireMessage>) => {
			if (event.data && typeof event.data === "object") onMessage(event.data);
		};
	}

	const onStorage = (event: StorageEvent): void => {
		if (event.key !== `${STORAGE_PREFIX}${boardId}` || !event.newValue) return;
		try {
			const parsed: unknown = JSON.parse(event.newValue);
			if (Array.isArray(parsed)) {
				onMessage({ type: "ops", senderId: "__storage__", ops: parsed as BoardOp[] });
			}
		} catch {
			return;
		}
	};
	if (typeof window !== "undefined") {
		window.addEventListener("storage", onStorage);
	}

	return {
		send: (msg) => {
			channel?.postMessage(msg);
		},
		close: () => {
			channel?.close();
			if (typeof window !== "undefined") {
				window.removeEventListener("storage", onStorage);
			}
		},
	};
}

export function sortCursors(cursors: ReadonlyMap<string, CursorPresence>): readonly CursorPresence[] {
	return Array.from(cursors.values()).sort((a, b) => (a.peerId < b.peerId ? -1 : a.peerId > b.peerId ? 1 : 0));
}
