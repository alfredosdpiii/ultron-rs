import {
	DEFAULT_CURSOR_TTL_MS,
	applyLocalOp,
	applyRemoteDelta,
	buildSnapshot,
	canActorRedo,
	canActorUndo,
	computeDeltaSince,
	createBoardState,
	exportJson,
	exportSvg,
	nextOpClock,
	nextZOrder,
	normalizeScene,
	pruneExpiredCursors,
	redoActorOp,
	removeCursor,
	setBoardRole,
	undoActorOp,
	upsertCursor,
	visibleElements,
} from "./reconcile.ts";
import {
	type BoardTransport,
	type BoardWireMessage,
	createBoardTransport,
	loadPersistedOps,
	persistBoardOps,
	sortCursors,
} from "./sync.ts";
import type {
	BoardOp,
	BoardRole,
	BoardSnapshot,
	BoardState,
	CursorInputKind,
	CursorPresence,
	ElementKind,
	NormalizedElement,
} from "./types.ts";

export const PALETTE_COLORS = ["#1f2937", "#dc2626", "#2563eb", "#16a34a", "#d97706", "#7c3aed"] as const;

export type BoardConfig = {
	readonly boardId: string;
	readonly peerId: string;
	readonly label: string;
	readonly role: BoardRole;
};

export type CanvasTestHandle = {
	readonly getBoardId: () => string;
	readonly getPeerId: () => string;
	readonly getRole: () => BoardRole;
	readonly isConnected: () => boolean;
	readonly getNormalizedScene: () => readonly NormalizedElement[];
	readonly getSnapshot: () => BoardSnapshot;
	readonly getExportJson: () => string;
	readonly getExportSvg: () => string;
	readonly getCursors: () => readonly CursorPresence[];
	readonly setRole: (role: BoardRole) => void;
	readonly disconnect: () => void;
	readonly reconnect: () => void;
	readonly addAgentElement: (label?: string, x?: number, y?: number) => BoardOp | null;
	readonly seedElements: (count: number) => number;
	readonly injectRemoteCursor: (peerId: string, x: number, y: number, color: string, label: string, kind?: CursorInputKind) => void;
	readonly expireCursorsNow: (nowMs: number) => number;
};

export function readBoardQueryConfig(): BoardConfig {
	if (typeof window === "undefined") {
		return { boardId: "default-board", peerId: "peer-local", label: "Editor", role: "editor" };
	}
	const params = new URLSearchParams(window.location.search);
	const boardId = params.get("board")?.trim() || "default-board";
	const peerId = params.get("peer")?.trim() || `peer-${Math.random().toString(36).slice(2, 8)}`;
	const label = params.get("label")?.trim() || peerId;
	const role: BoardRole = params.get("role") === "readonly" ? "readonly" : "editor";
	return { boardId, peerId, label, role };
}

export function pickPeerColor(peerId: string): string {
	let hash = 0;
	for (let i = 0; i < peerId.length; i++) hash = (hash * 31 + peerId.charCodeAt(i)) | 0;
	return PALETTE_COLORS[Math.abs(hash) % PALETTE_COLORS.length] ?? "#2563eb";
}

function defaultGeometry(kind: ElementKind, x: number, y: number, textLabel?: string) {
	if (kind === "pen") return { x, y, w: 60, h: 30, points: [x, y, x + 24, y + 12, x + 56, y + 24] };
	if (kind === "line" || kind === "arrow") return { x, y, w: 120, h: 40, x2: x + 120, y2: y + 40 };
	if (kind === "text") return { x, y, w: 160, h: 28, text: textLabel || "Note", fontSize: 18 };
	return { x, y, w: 120, h: 72 };
}

export function makeElementOp(args: {
	readonly state: BoardState;
	readonly actorId: string;
	readonly kind: ElementKind;
	readonly x: number;
	readonly y: number;
	readonly color: string;
	readonly strokeWidth: number;
	readonly source: "human" | "agent";
	readonly textLabel?: string;
}): BoardOp {
	const clock = nextOpClock(args.state);
	const elId = `${args.source === "agent" ? "agent" : args.actorId}-el-${clock}`;
	const fill = args.kind === "rect" || args.kind === "ellipse" ? "rgba(37,99,235,0.08)" : "none";
	return {
		opId: `${args.actorId}:${clock}:${elId}`,
		boardId: args.state.boardId,
		elementId: elId,
		kind: args.source === "agent" ? "agent_edit" : "create",
		actorId: args.actorId,
		opClock: clock,
		updatedAt: Date.now(),
		baseClock: args.state.clock,
		payload: {
			kind: args.kind,
			zOrder: nextZOrder(args.state),
			geometry: defaultGeometry(args.kind, args.x, args.y, args.textLabel),
			style: { color: args.color, strokeWidth: args.strokeWidth, fill },
		},
	};
}

function makeSeedOps(board: BoardState, count: number): BoardOp[] {
	const ops: BoardOp[] = [];
	let clock = nextOpClock(board);
	let z = nextZOrder(board);
	for (let i = 0; i < count; i++) {
		ops.push({
			opId: `seed:${clock}:${i}`,
			boardId: board.boardId,
			elementId: `seed-el-${i}`,
			kind: "create",
			actorId: "seed-actor",
			opClock: clock++,
			updatedAt: Date.now(),
			payload: {
				kind: i % 3 === 0 ? "rect" : i % 3 === 1 ? "ellipse" : "line",
				zOrder: z++,
				geometry: { x: (i % 40) * 28, y: Math.floor(i / 40) * 24, w: 20, h: 16 },
				style: { color: PALETTE_COLORS[i % PALETTE_COLORS.length] ?? "#1f2937", strokeWidth: 1.5, fill: "none" },
			},
		});
	}
	return ops;
}

export class CanvasBoardController {
	readonly config: BoardConfig;
	board: BoardState;
	cursors: Map<string, CursorPresence> = new Map();
	connected = true;
	notice = "";
	private transport: BoardTransport | null = null;
	private expiryTimer: ReturnType<typeof setInterval> | null = null;
	private readonly listeners = new Set<() => void>();

	constructor(config: BoardConfig) {
		this.config = config;
		this.board = createBoardState(config.boardId, config.role, loadPersistedOps(config.boardId));
	}

	subscribe(listener: () => void): () => void {
		this.listeners.add(listener);
		return () => {
			this.listeners.delete(listener);
		};
	}

	private emit(): void {
		for (const listener of this.listeners) listener();
	}

	start(): () => void {
		const transport = createBoardTransport(this.config.boardId, (msg) => this.onWireMessage(msg));
		this.transport = transport;
		transport.send({
			type: "sync_request",
			senderId: this.config.peerId,
			knownOpIds: Array.from(this.board.opIds),
		});
		this.expiryTimer = setInterval(() => {
			if (this.cursors.size === 0) return;
			const pruned = pruneExpiredCursors(this.cursors, Date.now());
			if (pruned.size !== this.cursors.size) {
				this.cursors = pruned;
				this.emit();
			}
		}, 500);
		const onUnload = (): void => {
			transport.send({ type: "cursor_leave", senderId: this.config.peerId, peerId: this.config.peerId });
		};
		window.addEventListener("beforeunload", onUnload);
		return () => {
			if (this.expiryTimer) clearInterval(this.expiryTimer);
			this.expiryTimer = null;
			window.removeEventListener("beforeunload", onUnload);
			transport.send({ type: "cursor_leave", senderId: this.config.peerId, peerId: this.config.peerId });
			transport.close();
			this.transport = null;
		};
	}

	private onWireMessage(msg: BoardWireMessage): void {
		if (!this.connected || msg.senderId === this.config.peerId) return;
		if (msg.type === "ops") {
			const next = applyRemoteDelta(this.board, msg.ops);
			if (next !== this.board) {
				this.board = next;
				persistBoardOps(next.boardId, next.ops);
				this.emit();
			}
		} else if (msg.type === "sync_request") {
			const delta = computeDeltaSince(this.board, new Set(msg.knownOpIds));
			if (delta.length > 0) this.transport?.send({ type: "ops", senderId: this.config.peerId, ops: delta });
		} else if (msg.type === "cursor") {
			this.cursors = upsertCursor(this.cursors, msg.cursor, Date.now(), DEFAULT_CURSOR_TTL_MS);
			this.emit();
		} else if (msg.type === "cursor_leave") {
			this.cursors = removeCursor(this.cursors, msg.peerId);
			this.emit();
		}
	}

	commitLocal(op: BoardOp): BoardOp | null {
		const res = applyLocalOp(this.board, op);
		if (!res.ok) {
			this.notice = res.reason === "readonly" ? "Read-only mode: mutations blocked" : "Invalid operation";
			this.emit();
			return null;
		}
		this.board = res.state;
		this.notice = "";
		if (this.connected) {
			persistBoardOps(res.state.boardId, res.state.ops);
			this.transport?.send({ type: "ops", senderId: this.config.peerId, ops: [res.op] });
		}
		this.emit();
		return res.op;
	}

	deleteElement(id: string): BoardOp | null {
		const clock = nextOpClock(this.board);
		return this.commitLocal({
			opId: `del:${this.config.peerId}:${clock}:${id}`,
			boardId: this.board.boardId,
			elementId: id,
			kind: "delete",
			actorId: this.config.peerId,
			opClock: clock,
			updatedAt: Date.now(),
			baseClock: this.board.clock,
			payload: {},
		});
	}

	undo(): void {
		const res = undoActorOp(this.board, this.config.peerId, Date.now());
		if (!res.ok) {
			this.notice = res.reason === "readonly" ? "Read-only mode: undo blocked" : "Nothing to undo";
			this.emit();
			return;
		}
		this.board = res.state;
		if (this.connected) {
			persistBoardOps(res.state.boardId, res.state.ops);
			this.transport?.send({ type: "ops", senderId: this.config.peerId, ops: [res.op] });
		}
		this.emit();
	}

	redo(): void {
		const res = redoActorOp(this.board, this.config.peerId, Date.now());
		if (!res.ok) {
			this.notice = res.reason === "readonly" ? "Read-only mode: redo blocked" : "Nothing to redo";
			this.emit();
			return;
		}
		this.board = res.state;
		if (this.connected) {
			persistBoardOps(res.state.boardId, res.state.ops);
			this.transport?.send({ type: "ops", senderId: this.config.peerId, ops: [res.op] });
		}
		this.emit();
	}

	addAgentElement(label = "Agent Node", x = 320, y = 180): BoardOp | null {
		const op = makeElementOp({
			state: this.board,
			actorId: "agent-roam",
			kind: "rect",
			x,
			y,
			color: "#7c3aed",
			strokeWidth: 2,
			source: "agent",
			textLabel: label,
		});
		const applied = this.commitLocal(op);
		if (applied && this.connected) {
			const agentCursor = { peerId: "agent-roam", x: x + 60, y: y + 36, color: "#7c3aed", label: "Agent", kind: "agent" as const };
			this.cursors = upsertCursor(this.cursors, agentCursor, Date.now(), 1500);
			this.transport?.send({ type: "cursor", senderId: this.config.peerId, cursor: agentCursor });
			this.emit();
		}
		return applied;
	}

	sendCursor(x: number, y: number, color: string, kind: CursorInputKind): void {
		if (!this.connected) return;
		this.transport?.send({
			type: "cursor",
			senderId: this.config.peerId,
			cursor: { peerId: this.config.peerId, x, y, color, label: this.config.label, kind, sentAt: performance.now() },
		});
	}

	setRole(role: BoardRole): void {
		this.board = setBoardRole(this.board, role);
		this.notice = role === "readonly" ? "Read-only mode enabled" : "Editor mode enabled";
		this.emit();
	}

	disconnect(): void {
		if (!this.connected) return;
		this.transport?.send({ type: "cursor_leave", senderId: this.config.peerId, peerId: this.config.peerId });
		this.connected = false;
		this.notice = "Offline: local edits queued until reconnect";
		this.emit();
	}

	reconnect(): void {
		if (this.connected) return;
		this.connected = true;
		const merged = applyRemoteDelta(this.board, loadPersistedOps(this.config.boardId));
		this.board = merged;
		persistBoardOps(merged.boardId, merged.ops);
		this.transport?.send({ type: "ops", senderId: this.config.peerId, ops: merged.ops });
		this.transport?.send({ type: "sync_request", senderId: this.config.peerId, knownOpIds: Array.from(merged.opIds) });
		this.notice = "Reconnected and reconciled";
		this.emit();
	}

	canUndo(): boolean {
		return canActorUndo(this.board, this.config.peerId);
	}

	canRedo(): boolean {
		return canActorRedo(this.board, this.config.peerId);
	}

	toTestHandle(): CanvasTestHandle {
		return {
			getBoardId: () => this.board.boardId,
			getPeerId: () => this.config.peerId,
			getRole: () => this.board.role,
			isConnected: () => this.connected,
			getNormalizedScene: () => normalizeScene(this.board),
			getSnapshot: () => buildSnapshot(this.board, Date.now()),
			getExportJson: () => exportJson(buildSnapshot(this.board, Date.now())),
			getExportSvg: () => exportSvg(buildSnapshot(this.board, Date.now())),
			getCursors: () => sortCursors(this.cursors),
			setRole: (role) => this.setRole(role),
			disconnect: () => this.disconnect(),
			reconnect: () => this.reconnect(),
			addAgentElement: (label, x, y) => this.addAgentElement(label, x, y),
			seedElements: (count) => {
				this.board = applyRemoteDelta(this.board, makeSeedOps(this.board, count));
				this.emit();
				return visibleElements(this.board).length;
			},
			injectRemoteCursor: (peerId, x, y, color, label, kind = "mouse") => {
				this.cursors = upsertCursor(this.cursors, { peerId, x, y, color, label, kind }, Date.now(), DEFAULT_CURSOR_TTL_MS);
				this.emit();
			},
			expireCursorsNow: (nowMs) => {
				this.cursors = pruneExpiredCursors(this.cursors, nowMs);
				this.emit();
				return this.cursors.size;
			},
		};
	}
}
