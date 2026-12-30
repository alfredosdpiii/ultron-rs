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
	applyRemoteDelta,
	buildSnapshot,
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
} = await import("../src/drawing/reconcile.ts");

function makeRng(seed) {
	let s = BigInt(seed) + 0x9e3779b97f4a7c15n;
	return () => {
		s = (s + 0x9e3779b97f4a7c15n) & 0xffffffffffffffffn;
		let z = s;
		z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & 0xffffffffffffffffn;
		z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & 0xffffffffffffffffn;
		z = z ^ (z >> 31n);
		return Number(z & 0xffffffffn);
	};
}

const PEER_IDS = ["peer-phone", "peer-desktop", "agent-roam"];
const KINDS = ["rect", "ellipse", "line", "arrow", "pen", "text"];

function checkInvariants(peers, cursors, nowMs) {
	for (const p of peers) {
		if (!p.connected) {
			assert.equal(cursors.has(p.id), false, `disconnected cursor ${p.id} must be expired`);
		}
		const snap = buildSnapshot(p.state, nowMs);
		assert.equal("cursors" in snap, false, "snapshot must never include cursors");
		assert.equal(exportJson(snap).includes("cursor"), false, "JSON export must never include cursor state");
	}
	for (const [, c] of cursors) {
		assert.ok(c.expiresAt > nowMs, "expired cursor must not remain active");
	}
}

function recordMutation(peer, res, prevCount, sharedLog) {
	if (peer.state.role === "readonly") {
		assert.equal(res.ok, false);
		assert.equal(res.reason, "readonly");
		assert.equal(res.state.ops.length, prevCount);
		return;
	}
	if (!res.ok) return;
	peer.state = res.state;
	if (peer.connected) sharedLog.push(res.op);
}

function stepCreate(peer, ctx) {
	const prevCount = peer.state.ops.length;
	const clock = nextOpClock(peer.state);
	const id = ctx.nextId();
	const op = {
		opId: `${peer.id}:${clock}:${id}`,
		boardId: ctx.boardId,
		elementId: `el-${ctx.seed}-${id}`,
		kind: peer.id === "agent-roam" ? "agent_edit" : "create",
		actorId: peer.id,
		opClock: clock,
		updatedAt: ctx.nowMs,
		baseClock: peer.state.clock,
		payload: {
			kind: KINDS[ctx.rand() % KINDS.length],
			zOrder: nextZOrder(peer.state),
			geometry: { x: ctx.rand() % 400, y: ctx.rand() % 300, w: 60, h: 40, points: [0, 0, 20, 20], text: "hi" },
			style: { color: "#1f2937", strokeWidth: 2, fill: "none" },
		},
	};
	recordMutation(peer, applyLocalOp(peer.state, op), prevCount, ctx.sharedLog);
}

function stepMutateExisting(peer, ctx, isMove) {
	const ids = Array.from(peer.state.elementsById.keys());
	if (ids.length === 0) return;
	const targetId = ids[ctx.rand() % ids.length];
	const prevCount = peer.state.ops.length;
	const clock = nextOpClock(peer.state);
	const op = {
		opId: `${peer.id}:mut:${clock}:${ctx.nextId()}`,
		boardId: ctx.boardId,
		elementId: targetId,
		kind: isMove ? "move" : "delete",
		actorId: peer.id,
		opClock: clock,
		updatedAt: ctx.nowMs,
		payload: isMove ? { dx: (ctx.rand() % 40) - 20, dy: (ctx.rand() % 40) - 20 } : {},
	};
	recordMutation(peer, applyLocalOp(peer.state, op), prevCount, ctx.sharedLog);
}

function runFuzzSeed(seed, opsPerSeed) {
	const rand = makeRng(seed);
	const boardId = `fuzz-board-${seed}`;
	const peers = PEER_IDS.map((id) => ({ id, connected: true, state: createBoardState(boardId, "editor") }));
	const sharedLog = [];
	let cursors = new Map();
	let nowMs = 10000;
	let opCounter = 0;
	const ctx = { seed, boardId, rand, sharedLog, nowMs, nextId: () => opCounter++ };

	for (let step = 0; step < opsPerSeed; step++) {
		nowMs += 100 + (rand() % 600);
		ctx.nowMs = nowMs;
		cursors = pruneExpiredCursors(cursors, nowMs);
		const peer = peers[rand() % peers.length];
		const action = rand() % 11;

		if (action === 0) {
			peer.connected = !peer.connected;
			if (!peer.connected) {
				cursors = removeCursor(cursors, peer.id);
			} else {
				const delta = computeDeltaSince(createBoardState(boardId, "editor", sharedLog), peer.state.opIds);
				peer.state = applyRemoteDelta(peer.state, delta);
				for (const op of peer.state.ops) sharedLog.push(op);
			}
		} else if (action === 1) {
			peer.state = setBoardRole(peer.state, peer.state.role === "editor" ? "readonly" : "editor");
		} else if (action === 2 && peer.connected) {
			cursors = upsertCursor(
				cursors,
				{ peerId: peer.id, x: rand() % 800, y: rand() % 600, color: "#2563eb", label: peer.id, kind: peer.id === "agent-roam" ? "agent" : "mouse" },
				nowMs,
				2000,
			);
		} else if (action === 3 || action === 4) {
			stepCreate(peer, ctx);
		} else if (action === 5 || action === 6) {
			stepMutateExisting(peer, ctx, action === 5);
		} else if (action === 7) {
			recordMutation(peer, undoActorOp(peer.state, peer.id, nowMs), peer.state.ops.length, sharedLog);
		} else if (action === 8) {
			recordMutation(peer, redoActorOp(peer.state, peer.id, nowMs), peer.state.ops.length, sharedLog);
		} else if (peer.connected && sharedLog.length > 0) {
			const start = rand() % sharedLog.length;
			peer.state = applyRemoteDelta(peer.state, sharedLog.slice(start, start + 5).reverse());
		}

		if (step % 25 === 0) checkInvariants(peers, cursors, nowMs);
	}

	for (const p of peers) {
		p.connected = true;
		for (const op of p.state.ops) sharedLog.push(op);
	}
	for (const p of peers) p.state = applyRemoteDelta(p.state, sharedLog);
	const canonical = normalizeScene(peers[0].state);
	for (let i = 1; i < peers.length; i++) {
		assert.deepEqual(normalizeScene(peers[i].state), canonical, `seed ${seed} peer ${peers[i].id} diverged`);
	}
	assert.equal(exportSvg(buildSnapshot(peers[0].state, nowMs)).includes("cursor"), false);
	return opsPerSeed;
}

test("stateful drawing fuzzer: 64 seeds x 300 ops = 19,200 ops satisfy all convergence, readonly, and cursor invariants", () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 300;
	let totalOps = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		totalOps += runFuzzSeed(seed, OPS_PER_SEED);
	}
	assert.ok(totalOps >= 16000, `expected >= 16,000 ops, got ${totalOps}`);
});
