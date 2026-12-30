import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const SDK_V1 = path.resolve(WEB_ROOT, "../../packages/roam-sdk/src/v1");

const ALIASES = {
	"@ultron/roam/v1": path.join(SDK_V1, "index.ts"),
	"@ultron/roam/v1/web": path.join(SDK_V1, "web.ts"),
	"@ultron/roam/v1/web/kit": path.join(SDK_V1, "web-kit.ts"),
};

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (Object.prototype.hasOwnProperty.call(ALIASES, specifier)) {
			return { url: pathToFileURL(ALIASES[specifier]).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const {
	applyLocalOp,
	applyPinchZoom,
	applyRemoteDelta,
	buildSnapshot,
	canActorRedo,
	canActorUndo,
	computeDeltaSince,
	createBoardState,
	exportJson,
	exportSvg,
	nextOpClock,
	normalizeScene,
	panCamera,
	pruneExpiredCursors,
	reconcileOps,
	redoActorOp,
	removeCursor,
	setBoardRole,
	undoActorOp,
	upsertCursor,
	visibleElements,
	zoomCameraAt,
} = await import("../src/drawing/reconcile.ts");

function makeOp(overrides) {
	return {
		opId: overrides.opId,
		boardId: overrides.boardId ?? "board-1",
		elementId: overrides.elementId ?? "el-1",
		kind: overrides.kind ?? "create",
		actorId: overrides.actorId ?? "peer-a",
		opClock: overrides.opClock ?? 1,
		updatedAt: overrides.updatedAt ?? 1000,
		baseClock: overrides.baseClock ?? 0,
		payload: overrides.payload ?? {
			kind: "rect",
			zOrder: 1,
			geometry: { x: 10, y: 20, w: 100, h: 60 },
			style: { color: "#2563eb", strokeWidth: 2, fill: "none" },
		},
	};
}

test("concurrent move and delete converge identically across arbitrary delivery orders", () => {
	const create = makeOp({ opId: "op-1", opClock: 1, actorId: "peer-a", kind: "create" });
	const move = makeOp({ opId: "op-2", opClock: 2, actorId: "peer-a", kind: "move", payload: { dx: 40, dy: 15 } });
	const del = makeOp({ opId: "op-3", opClock: 2, actorId: "peer-b", kind: "delete", payload: {} });

	const peerA = applyRemoteDelta(createBoardState("board-1"), [create, move, del]);
	const peerB = applyRemoteDelta(createBoardState("board-1"), [del, create, move]);
	const peerC = applyRemoteDelta(createBoardState("board-1"), [move, del, create, move, del]);

	assert.deepEqual(normalizeScene(peerA), normalizeScene(peerB));
	assert.deepEqual(normalizeScene(peerA), normalizeScene(peerC));
	assert.equal(visibleElements(peerA).length, 0);
	assert.equal(peerA.elementsById.get("el-1")?.deleted, true);
});

test("duplicate ops and out-of-order delivery are idempotent and preserve element identity", () => {
	const ops = [
		makeOp({ opId: "c1", elementId: "box-1", opClock: 1, actorId: "peer-a", payload: { kind: "rect", zOrder: 1, geometry: { x: 0, y: 0, w: 50, h: 50 }, style: { color: "#111", strokeWidth: 2, fill: "none" } } }),
		makeOp({ opId: "r1", elementId: "box-1", opClock: 2, actorId: "peer-a", kind: "resize", payload: { geometry: { x: 0, y: 0, w: 90, h: 70 } } }),
		makeOp({ opId: "s1", elementId: "box-1", opClock: 3, actorId: "peer-b", kind: "style", payload: { style: { color: "#dc2626" } } }),
	];
	let state = createBoardState("board-1");
	state = applyRemoteDelta(state, [ops[2], ops[0], ops[2]]);
	state = applyRemoteDelta(state, [ops[1], ops[0], ops[1]]);

	const el = state.elementsById.get("box-1");
	assert.ok(el);
	assert.equal(el.id, "box-1");
	assert.equal(el.geometry.w, 90);
	assert.equal(el.style.color, "#dc2626");
	assert.equal(state.ops.length, 3);
});

test("deterministic z-ordering tie-breaking on concurrent zOrder conflicts", () => {
	const a = makeOp({ opId: "a", elementId: "el-z", opClock: 1, actorId: "peer-a", payload: { kind: "rect", zOrder: 5, geometry: { x: 0, y: 0, w: 10, h: 10 }, style: { color: "#111", strokeWidth: 1, fill: "none" } } });
	const b = makeOp({ opId: "b", elementId: "el-a", opClock: 1, actorId: "peer-b", payload: { kind: "ellipse", zOrder: 5, geometry: { x: 5, y: 5, w: 10, h: 10 }, style: { color: "#222", strokeWidth: 1, fill: "none" } } });

	const s1 = reconcileOps([a, b]);
	const s2 = reconcileOps([b, a]);
	assert.deepEqual(
		s1.orderedElements.map((e) => e.id),
		["el-a", "el-z"],
	);
	assert.deepEqual(
		s2.orderedElements.map((e) => e.id),
		["el-a", "el-z"],
	);
});

test("undo and redo are actor-scoped and do not corrupt other peers edits", () => {
	let state = createBoardState("board-1");
	const r1 = applyLocalOp(state, makeOp({ opId: "a1", elementId: "el-a", opClock: 1, actorId: "peer-a" }));
	assert.equal(r1.ok, true);
	state = r1.state;

	const r2 = applyLocalOp(state, makeOp({ opId: "b1", elementId: "el-b", opClock: 2, actorId: "peer-b", payload: { kind: "ellipse", zOrder: 2, geometry: { x: 50, y: 50, w: 40, h: 40 }, style: { color: "#16a34a", strokeWidth: 2, fill: "none" } } }));
	assert.equal(r2.ok, true);
	state = r2.state;

	assert.equal(canActorUndo(state, "peer-a"), true);
	const undone = undoActorOp(state, "peer-a", 2000);
	assert.equal(undone.ok, true);
	state = undone.state;

	assert.equal(visibleElements(state).map((e) => e.id).join(","), "el-b");
	assert.equal(canActorRedo(state, "peer-a"), true);

	const redone = redoActorOp(state, "peer-a", 2100);
	assert.equal(redone.ok, true);
	state = redone.state;
	assert.deepEqual(
		visibleElements(state).map((e) => e.id),
		["el-a", "el-b"],
	);
});

test("stale base and reconnect delta reconciliation converge without loss", () => {
	const initOp = makeOp({ opId: "init", elementId: "shared-1", opClock: 1, actorId: "peer-a" });
	let online = applyRemoteDelta(createBoardState("board-1"), [initOp]);
	let offline = applyRemoteDelta(createBoardState("board-1"), [initOp]);

	const onlineEdit = applyLocalOp(online, makeOp({ opId: "on-1", elementId: "agent-1", kind: "agent_edit", opClock: nextOpClock(online), actorId: "agent-roam", baseClock: online.clock }));
	assert.equal(onlineEdit.ok, true);
	online = onlineEdit.state;

	const staleOfflineEdit = applyLocalOp(offline, makeOp({ opId: "off-1", elementId: "phone-1", opClock: 2, actorId: "peer-phone", baseClock: 1 }));
	assert.equal(staleOfflineEdit.ok, true);
	offline = staleOfflineEdit.state;

	const deltaToOffline = computeDeltaSince(online, offline.opIds);
	const deltaToOnline = computeDeltaSince(offline, online.opIds);
	offline = applyRemoteDelta(offline, deltaToOffline);
	online = applyRemoteDelta(online, deltaToOnline);

	assert.deepEqual(normalizeScene(online), normalizeScene(offline));
	assert.equal(visibleElements(online).length, 3);
});

test("read-only role demotion blocks all local mutations while still applying remote updates", () => {
	let state = createBoardState("board-1");
	const created = applyLocalOp(state, makeOp({ opId: "e1", elementId: "el-1", opClock: 1, actorId: "peer-a" }));
	assert.equal(created.ok, true);
	state = setBoardRole(created.state, "readonly");

	const blockedCreate = applyLocalOp(state, makeOp({ opId: "e2", elementId: "el-2", opClock: 2, actorId: "peer-a" }));
	assert.equal(blockedCreate.ok, false);
	assert.equal(blockedCreate.reason, "readonly");

	const blockedUndo = undoActorOp(state, "peer-a", 3000);
	assert.equal(blockedUndo.ok, false);
	assert.equal(blockedUndo.reason, "readonly");

	const afterRemote = applyRemoteDelta(state, [makeOp({ opId: "r2", elementId: "el-remote", opClock: 2, actorId: "peer-b" })]);
	assert.equal(visibleElements(afterRemote).length, 2);
});

test("cursors expire on disconnect/TTL and are never serialized into snapshots or exports", () => {
	let state = createBoardState("board-1");
	state = applyRemoteDelta(state, [
		makeOp({ opId: "p1", elementId: "pen-1", opClock: 1, actorId: "peer-a", payload: { kind: "pen", zOrder: 1, geometry: { x: 10, y: 10, w: 40, h: 20, points: [10, 10, 30, 20, 50, 30] }, style: { color: "#111", strokeWidth: 2, fill: "none" } } }),
		makeOp({ opId: "t1", elementId: "txt-1", opClock: 2, actorId: "agent-roam", kind: "agent_edit", payload: { kind: "text", zOrder: 2, geometry: { x: 20, y: 60, w: 120, h: 24, text: "Hello <Canvas>", fontSize: 18 }, style: { color: "#7c3aed", strokeWidth: 2, fill: "none" } } }),
	]);

	let cursors = new Map();
	cursors = upsertCursor(cursors, { peerId: "peer-a", x: 120, y: 240, color: "#dc2626", label: "Phone", kind: "touch" }, 1000, 4000);
	cursors = upsertCursor(cursors, { peerId: "peer-b", x: 300, y: 100, color: "#2563eb", label: "Desktop", kind: "mouse" }, 2000, 4000);
	assert.equal(cursors.size, 2);

	cursors = removeCursor(cursors, "peer-a");
	assert.equal(cursors.has("peer-a"), false);
	assert.equal(pruneExpiredCursors(cursors, 5999).size, 1);
	assert.equal(pruneExpiredCursors(cursors, 6000).size, 0);

	const snap = buildSnapshot(state, 5000);
	const json = exportJson(snap);
	const svg = exportSvg(snap);

	assert.equal("cursors" in snap, false);
	assert.equal(json.includes("cursor"), false);
	assert.equal(svg.includes("cursor"), false);
	assert.equal(svg.includes("&lt;Canvas&gt;"), true);
});

test("huge 1000-element board reconciles deterministically and touch pinch zoom clamps cleanly", () => {
	const ops = [];
	for (let i = 0; i < 1050; i++) {
		ops.push(
			makeOp({
				opId: `bulk-${i}`,
				elementId: `el-${i}`,
				opClock: i + 1,
				actorId: i % 2 === 0 ? "peer-a" : "peer-b",
				payload: {
					kind: i % 3 === 0 ? "rect" : i % 3 === 1 ? "ellipse" : "arrow",
					zOrder: i + 1,
					geometry: { x: (i % 50) * 20, y: Math.floor(i / 50) * 20, w: 16, h: 12 },
					style: { color: "#1f2937", strokeWidth: 1.5, fill: "none" },
				},
			}),
		);
	}
	const forward = applyRemoteDelta(createBoardState("board-1"), ops);
	const reversed = applyRemoteDelta(createBoardState("board-1"), [...ops].reverse());
	assert.equal(visibleElements(forward).length, 1050);
	assert.deepEqual(normalizeScene(forward), normalizeScene(reversed));

	let cam = { x: 0, y: 0, zoom: 1 };
	cam = panCamera(cam, 40, -25);
	assert.deepEqual(cam, { x: 40, y: -25, zoom: 1 });
	cam = applyPinchZoom(cam, 100, 200, 100, 100);
	assert.equal(cam.zoom, 2);
	cam = zoomCameraAt(cam, 10, 100, 100);
	assert.equal(cam.zoom, 5);
	cam = zoomCameraAt(cam, 0.01, 100, 100);
	assert.equal(cam.zoom, 0.2);
});
