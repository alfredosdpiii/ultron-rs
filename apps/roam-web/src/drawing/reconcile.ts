import type {
	BoardElement,
	BoardOp,
	BoardOpKind,
	BoardRole,
	BoardSnapshot,
	BoardState,
	CameraState,
	CursorInputKind,
	CursorPresence,
	ElementGeometry,
	ElementStyle,
	MutationResult,
	NormalizedElement,
} from "./types.ts";

export const DEFAULT_CURSOR_TTL_MS = 4000;
export const MIN_CAMERA_ZOOM = 0.2;
export const MAX_CAMERA_ZOOM = 5.0;

const DEFAULT_STYLE: ElementStyle = {
	color: "#1f2937",
	strokeWidth: 2,
	fill: "none",
	opacity: 1,
};

export function roundCoord(value: number): number {
	return Math.round(value * 100) / 100;
}

export function normalizeGeometry(g: ElementGeometry): ElementGeometry {
	const out: {
		x: number;
		y: number;
		w: number;
		h: number;
		rotation?: number;
		points?: readonly number[];
		x2?: number;
		y2?: number;
		text?: string;
		fontSize?: number;
	} = {
		x: roundCoord(g.x),
		y: roundCoord(g.y),
		w: roundCoord(g.w),
		h: roundCoord(g.h),
	};
	if (g.rotation !== undefined) out.rotation = roundCoord(g.rotation);
	if (g.points !== undefined) out.points = g.points.map(roundCoord);
	if (g.x2 !== undefined) out.x2 = roundCoord(g.x2);
	if (g.y2 !== undefined) out.y2 = roundCoord(g.y2);
	if (g.text !== undefined) out.text = g.text;
	if (g.fontSize !== undefined) out.fontSize = roundCoord(g.fontSize);
	return out;
}

export function compareOpOrder(a: BoardOp, b: BoardOp): number {
	if (a.opClock !== b.opClock) return a.opClock - b.opClock;
	if (a.actorId !== b.actorId) return a.actorId < b.actorId ? -1 : 1;
	return a.opId < b.opId ? -1 : a.opId > b.opId ? 1 : 0;
}

export function compareElementOrder(a: BoardElement, b: BoardElement): number {
	if (a.zOrder !== b.zOrder) return a.zOrder - b.zOrder;
	return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

function shiftGeometry(g: ElementGeometry, dx: number, dy: number): ElementGeometry {
	return normalizeGeometry({
		...g,
		x: g.x + dx,
		y: g.y + dy,
		...(g.x2 !== undefined ? { x2: g.x2 + dx } : {}),
		...(g.y2 !== undefined ? { y2: g.y2 + dy } : {}),
		...(g.points !== undefined
			? { points: g.points.map((v, idx) => (idx % 2 === 0 ? v + dx : v + dy)) }
			: {}),
	});
}

function stampOp(existing: BoardElement, op: BoardOp): BoardElement {
	return { ...existing, updatedAt: op.updatedAt, actorId: op.actorId, opClock: op.opClock };
}

function applyCreate(existing: BoardElement | undefined, op: BoardOp): BoardElement {
	const geometry = op.payload.geometry
		? normalizeGeometry(op.payload.geometry)
		: existing?.geometry ?? { x: 0, y: 0, w: 120, h: 80 };
	const style: ElementStyle = { ...DEFAULT_STYLE, ...existing?.style, ...op.payload.style };
	return {
		id: op.elementId,
		kind: op.payload.kind ?? existing?.kind ?? "rect",
		zOrder: op.payload.zOrder ?? existing?.zOrder ?? op.opClock,
		geometry,
		style,
		deleted: false,
		updatedAt: op.updatedAt,
		actorId: op.actorId,
		opClock: op.opClock,
		source: op.kind === "agent_edit" ? "agent" : existing?.source ?? "human",
	};
}

type ExistingOpHandler = (existing: BoardElement, op: BoardOp) => BoardElement;

const EXISTING_OP_HANDLERS: Readonly<Record<Exclude<BoardOpKind, "create" | "agent_edit">, ExistingOpHandler>> = {
	move: (existing, op) => {
		const geometry = op.payload.geometry
			? normalizeGeometry(op.payload.geometry)
			: shiftGeometry(existing.geometry, op.payload.dx ?? 0, op.payload.dy ?? 0);
		return { ...stampOp(existing, op), geometry };
	},
	resize: (existing, op) => {
		if (!op.payload.geometry) return existing;
		return { ...stampOp(existing, op), geometry: normalizeGeometry({ ...existing.geometry, ...op.payload.geometry }) };
	},
	style: (existing, op) => ({
		...stampOp(existing, op),
		style: { ...existing.style, ...op.payload.style },
	}),
	reorder: (existing, op) =>
		op.payload.zOrder === undefined ? existing : { ...stampOp(existing, op), zOrder: op.payload.zOrder },
	text: (existing, op) => ({
		...stampOp(existing, op),
		geometry: normalizeGeometry({
			...existing.geometry,
			...(op.payload.text !== undefined ? { text: op.payload.text } : {}),
			...(op.payload.fontSize !== undefined ? { fontSize: op.payload.fontSize } : {}),
		}),
	}),
	delete: (existing, op) => ({ ...stampOp(existing, op), deleted: true }),
	restore: (existing, op) => ({
		...stampOp(existing, op),
		deleted: false,
		...(op.payload.geometry ? { geometry: normalizeGeometry(op.payload.geometry) } : {}),
		...(op.payload.style ? { style: { ...existing.style, ...op.payload.style } } : {}),
		...(op.payload.zOrder !== undefined ? { zOrder: op.payload.zOrder } : {}),
	}),
};

function applySingleOp(map: Map<string, BoardElement>, op: BoardOp): void {
	const existing = map.get(op.elementId);
	if (op.kind === "create" || op.kind === "agent_edit") {
		map.set(op.elementId, applyCreate(existing, op));
		return;
	}
	if (!existing) return;
	map.set(op.elementId, EXISTING_OP_HANDLERS[op.kind](existing, op));
}

function dedupeAndSortOps(ops: readonly BoardOp[]): readonly BoardOp[] {
	const deduped = new Map<string, BoardOp>();
	for (const op of ops) {
		if (!deduped.has(op.opId)) deduped.set(op.opId, op);
	}
	return Array.from(deduped.values()).sort(compareOpOrder);
}

export function reconcileOps(ops: readonly BoardOp[]): {
	readonly ops: readonly BoardOp[];
	readonly opIds: ReadonlySet<string>;
	readonly elementsById: ReadonlyMap<string, BoardElement>;
	readonly orderedElements: readonly BoardElement[];
	readonly clock: number;
} {
	const sorted = dedupeAndSortOps(ops);
	const elementsById = new Map<string, BoardElement>();
	let clock = 0;
	for (const op of sorted) {
		if (op.opClock > clock) clock = op.opClock;
		applySingleOp(elementsById, op);
	}
	return {
		ops: sorted,
		opIds: new Set(sorted.map((op) => op.opId)),
		elementsById,
		orderedElements: Array.from(elementsById.values()).sort(compareElementOrder),
		clock,
	};
}

export function createBoardState(boardId: string, role: BoardRole = "editor", initialOps: readonly BoardOp[] = []): BoardState {
	return { boardId, role, ...reconcileOps(initialOps) };
}

export function setBoardRole(state: BoardState, role: BoardRole): BoardState {
	return state.role === role ? state : { ...state, role };
}

export function nextOpClock(state: BoardState): number {
	return state.clock + 1;
}

export function nextZOrder(state: BoardState): number {
	let maxZ = 0;
	for (const el of state.orderedElements) {
		if (el.zOrder > maxZ) maxZ = el.zOrder;
	}
	return maxZ + 1;
}

export function applyLocalOp(state: BoardState, op: BoardOp): MutationResult {
	if (state.role === "readonly") return { ok: false, reason: "readonly", state };
	if (op.boardId !== state.boardId) return { ok: false, reason: "invalid_op", state };
	if (state.opIds.has(op.opId)) return { ok: true, state, op };
	return { ok: true, op, state: { ...state, ...reconcileOps([...state.ops, op]) } };
}

export function applyRemoteDelta(state: BoardState, remoteOps: readonly BoardOp[]): BoardState {
	const fresh = remoteOps.filter((op) => op.boardId === state.boardId && !state.opIds.has(op.opId));
	if (fresh.length === 0) return state;
	return { ...state, ...reconcileOps([...state.ops, ...fresh]) };
}

export function computeDeltaSince(state: BoardState, knownOpIds: ReadonlySet<string>): readonly BoardOp[] {
	return state.ops.filter((op) => !knownOpIds.has(op.opId));
}

function replayElementBeforeOp(ops: readonly BoardOp[], targetOpId: string, elementId: string): BoardElement | undefined {
	const map = new Map<string, BoardElement>();
	for (const op of ops) {
		if (op.opId === targetOpId) break;
		if (op.elementId === elementId) applySingleOp(map, op);
	}
	return map.get(elementId);
}

function moveStackEntry(from: BoardOp[], to: BoardOp[], opId: string): void {
	const idx = from.findIndex((item) => item.opId === opId);
	if (idx === -1) return;
	const [entry] = from.splice(idx, 1);
	if (entry) to.push(entry);
}

function actorUndoRedoStacks(ops: readonly BoardOp[], actorId: string): {
	readonly undoable: BoardOp[];
	readonly redoable: BoardOp[];
} {
	const undoable: BoardOp[] = [];
	const redoable: BoardOp[] = [];
	for (const op of ops) {
		if (op.actorId !== actorId) continue;
		if (op.undoOf) {
			moveStackEntry(undoable, redoable, op.undoOf);
		} else if (op.redoOf) {
			moveStackEntry(redoable, undoable, op.redoOf);
		} else {
			undoable.push(op);
			redoable.length = 0;
		}
	}
	return { undoable, redoable };
}

export function canActorUndo(state: BoardState, actorId: string): boolean {
	return state.role !== "readonly" && actorUndoRedoStacks(state.ops, actorId).undoable.length > 0;
}

export function canActorRedo(state: BoardState, actorId: string): boolean {
	return state.role !== "readonly" && actorUndoRedoStacks(state.ops, actorId).redoable.length > 0;
}

function buildInverseOp(state: BoardState, target: BoardOp, actorId: string, nowMs: number, opId?: string): BoardOp {
	const clock = nextOpClock(state);
	const prev = replayElementBeforeOp(state.ops, target.opId, target.elementId);
	const base = {
		opId: opId ?? `undo:${actorId}:${clock}:${target.opId}`,
		boardId: state.boardId,
		elementId: target.elementId,
		actorId,
		opClock: clock,
		updatedAt: nowMs,
		baseClock: state.clock,
		undoOf: target.opId,
	};
	if (target.kind === "create" || target.kind === "agent_edit" || !prev) {
		return { ...base, kind: "delete", payload: {} };
	}
	return {
		...base,
		kind: "restore",
		payload: { geometry: prev.geometry, style: prev.style, zOrder: prev.zOrder },
	};
}

export function undoActorOp(state: BoardState, actorId: string, nowMs: number, opId?: string): MutationResult {
	if (state.role === "readonly") return { ok: false, reason: "readonly", state };
	const { undoable } = actorUndoRedoStacks(state.ops, actorId);
	const target = undoable[undoable.length - 1];
	if (!target) return { ok: false, reason: "nothing_to_undo", state };
	return applyLocalOp(state, buildInverseOp(state, target, actorId, nowMs, opId));
}

export function redoActorOp(state: BoardState, actorId: string, nowMs: number, opId?: string): MutationResult {
	if (state.role === "readonly") return { ok: false, reason: "readonly", state };
	const { redoable } = actorUndoRedoStacks(state.ops, actorId);
	const target = redoable[redoable.length - 1];
	if (!target) return { ok: false, reason: "nothing_to_redo", state };
	const clock = nextOpClock(state);
	const redoOp: BoardOp = {
		...target,
		opId: opId ?? `redo:${actorId}:${clock}:${target.opId}`,
		opClock: clock,
		updatedAt: nowMs,
		baseClock: state.clock,
		undoOf: undefined,
		redoOf: target.opId,
	};
	return applyLocalOp(state, redoOp);
}

export function upsertCursor(
	cursors: ReadonlyMap<string, CursorPresence>,
	input: {
		readonly peerId: string;
		readonly x: number;
		readonly y: number;
		readonly color: string;
		readonly label: string;
		readonly kind?: CursorInputKind;
	},
	nowMs: number,
	ttlMs = DEFAULT_CURSOR_TTL_MS,
): Map<string, CursorPresence> {
	const next = new Map(cursors);
	next.set(input.peerId, {
		peerId: input.peerId,
		x: roundCoord(input.x),
		y: roundCoord(input.y),
		color: input.color,
		label: input.label,
		kind: input.kind ?? "mouse",
		updatedAt: nowMs,
		expiresAt: nowMs + ttlMs,
	});
	return next;
}

export function removeCursor(cursors: ReadonlyMap<string, CursorPresence>, peerId: string): Map<string, CursorPresence> {
	const next = new Map(cursors);
	next.delete(peerId);
	return next;
}

export function pruneExpiredCursors(cursors: ReadonlyMap<string, CursorPresence>, nowMs: number): Map<string, CursorPresence> {
	const next = new Map<string, CursorPresence>();
	for (const [peerId, cursor] of cursors) {
		if (cursor.expiresAt > nowMs) next.set(peerId, cursor);
	}
	return next;
}

export function panCamera(camera: CameraState, dx: number, dy: number): CameraState {
	return { x: roundCoord(camera.x + dx), y: roundCoord(camera.y + dy), zoom: camera.zoom };
}

export function zoomCameraAt(
	camera: CameraState,
	factor: number,
	anchorX: number,
	anchorY: number,
	minZoom = MIN_CAMERA_ZOOM,
	maxZoom = MAX_CAMERA_ZOOM,
): CameraState {
	const nextZoom = Math.min(maxZoom, Math.max(minZoom, roundCoord(camera.zoom * factor)));
	if (nextZoom === camera.zoom) return camera;
	const worldX = (anchorX - camera.x) / camera.zoom;
	const worldY = (anchorY - camera.y) / camera.zoom;
	return { x: roundCoord(anchorX - worldX * nextZoom), y: roundCoord(anchorY - worldY * nextZoom), zoom: nextZoom };
}

export function applyPinchZoom(camera: CameraState, prevDist: number, nextDist: number, midX: number, midY: number): CameraState {
	if (prevDist <= 0 || nextDist <= 0) return camera;
	return zoomCameraAt(camera, nextDist / prevDist, midX, midY);
}

export function visibleElements(state: BoardState): readonly BoardElement[] {
	return state.orderedElements.filter((el) => !el.deleted);
}

export function normalizeScene(state: BoardState): readonly NormalizedElement[] {
	return visibleElements(state).map((el) => ({
		id: el.id,
		kind: el.kind,
		zOrder: el.zOrder,
		geometry: normalizeGeometry(el.geometry),
		style: {
			color: el.style.color,
			strokeWidth: el.style.strokeWidth,
			fill: el.style.fill,
			...(el.style.opacity !== undefined ? { opacity: el.style.opacity } : {}),
		},
		source: el.source,
	}));
}

export function buildSnapshot(state: BoardState, nowMs: number): BoardSnapshot {
	return {
		schemaVersion: 1,
		boardId: state.boardId,
		kind: "pi.canvas.board",
		clock: state.clock,
		opCount: state.ops.length,
		elements: visibleElements(state).map((el) => ({
			id: el.id,
			kind: el.kind,
			zOrder: el.zOrder,
			geometry: normalizeGeometry(el.geometry),
			style: { ...el.style },
			deleted: false,
			updatedAt: el.updatedAt,
			actorId: el.actorId,
			opClock: el.opClock,
			source: el.source,
		})),
		exportedAt: nowMs,
	};
}

export function exportJson(snapshot: BoardSnapshot): string {
	return JSON.stringify(snapshot, null, 2);
}

function escapeXml(raw: string): string {
	let out = "";
	for (const ch of raw) {
		if (ch === "&") out += "&amp;";
		else if (ch === "<") out += "&lt;";
		else if (ch === ">") out += "&gt;";
		else if (ch === '"') out += "&quot;";
		else if (ch === "'") out += "&#39;";
		else out += ch;
	}
	return out;
}

function pointsToSvgPath(points: readonly number[]): string {
	if (points.length < 2) return "";
	let d = `M ${points[0]} ${points[1]}`;
	for (let i = 2; i + 1 < points.length; i += 2) {
		d += ` L ${points[i]} ${points[i + 1]}`;
	}
	return d;
}

function renderElementSvg(el: BoardElement): string {
	const attrs = `data-element-id="${escapeXml(el.id)}" data-z="${el.zOrder}" data-source="${el.source}"`;
	const stroke = escapeXml(el.style.color);
	const fill = escapeXml(el.style.fill);
	const sw = el.style.strokeWidth;
	const { x, y, w, h, x2, y2, points, text, fontSize } = el.geometry;
	if (el.kind === "rect") {
		return `  <rect ${attrs} x="${x}" y="${y}" width="${w}" height="${h}" stroke="${stroke}" stroke-width="${sw}" fill="${fill}" />`;
	}
	if (el.kind === "ellipse") {
		return `  <ellipse ${attrs} cx="${roundCoord(x + w / 2)}" cy="${roundCoord(y + h / 2)}" rx="${roundCoord(Math.abs(w) / 2)}" ry="${roundCoord(Math.abs(h) / 2)}" stroke="${stroke}" stroke-width="${sw}" fill="${fill}" />`;
	}
	if (el.kind === "line" || el.kind === "arrow") {
		const arrowAttr = el.kind === "arrow" ? ' data-arrow="end"' : "";
		return `  <line ${attrs} x1="${x}" y1="${y}" x2="${x2 ?? roundCoord(x + w)}" y2="${y2 ?? roundCoord(y + h)}" stroke="${stroke}" stroke-width="${sw}"${arrowAttr} />`;
	}
	if (el.kind === "pen") {
		const d = pointsToSvgPath(points ?? []);
		return d ? `  <path ${attrs} d="${d}" stroke="${stroke}" stroke-width="${sw}" fill="none" stroke-linecap="round" stroke-linejoin="round" />` : "";
	}
	const size = fontSize ?? 18;
	return `  <text ${attrs} x="${x}" y="${roundCoord(y + size)}" fill="${stroke}" font-size="${size}">${escapeXml(text ?? "")}</text>`;
}

export function exportSvg(snapshot: BoardSnapshot, width = 1200, height = 800): string {
	const header = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" data-board-id="${escapeXml(snapshot.boardId)}" data-board-kind="${snapshot.kind}" data-clock="${snapshot.clock}">`;
	const body = snapshot.elements
		.filter((el) => !el.deleted)
		.map(renderElementSvg)
		.filter((line) => line.length > 0);
	return [header, ...body, "</svg>"].join("\n");
}
