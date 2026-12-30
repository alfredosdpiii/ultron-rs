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
	createInitialLayout,
	defaultChatChip,
	defaultFilesChip,
	collectLeaves,
	validateTreeInvariants,
	splitPane,
	addChipToPane,
	selectChip,
	reorderChip,
	moveChip,
	resizeSplit,
	closeChip,
	closePane,
	focusAdjacentPane,
	toggleZoomPane,
	phoneNavigateToPane,
	phoneBack,
	serializeLayout,
	deserializeLayout,
} = await import("../src/panes/tree.ts");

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

function collectSplitIds(node, out = []) {
	if (node.type === "leaf") return out;
	out.push(node.id);
	collectSplitIds(node.first, out);
	collectSplitIds(node.second, out);
	return out;
}

const DROP_ZONES = ["center", "left", "right", "top", "bottom"];
const DIRS = ["left", "right", "up", "down"];

function runPhoneStep(state, leaves, nextRand) {
	if (nextRand() % 2 === 0) {
		return phoneNavigateToPane(state, leaves[nextRand() % leaves.length].id);
	}
	const expectedPrev = state.phoneStack.length >= 2 ? state.phoneStack[state.phoneStack.length - 2] : null;
	const res = phoneBack(state);
	if (expectedPrev && res.restoredPaneId !== null) {
		assert.equal(res.restoredPaneId, expectedPrev);
		assert.equal(res.state.focusedPaneId, expectedPrev);
	}
	return res.state;
}

function applyFuzzStep(state, seed, counterRef, nextRand) {
	const leaves = collectLeaves(state.root);
	const splitIds = collectSplitIds(state.root);
	const pickLeaf = () => leaves[nextRand() % leaves.length];
	const action = nextRand() % 11;

	if (action === 0 && leaves.length < 10) {
		counterRef.n++;
		const axis = nextRand() % 2 === 0 ? "horizontal" : "vertical";
		return splitPane(state, pickLeaf().id, axis, {
			id: `fuzz-chip-${seed}-${counterRef.n}`,
			kind: counterRef.n % 2 === 0 ? "files" : "chat",
			title: `Pane ${counterRef.n}`,
			resourceId: `res-${counterRef.n}`,
			closable: true,
		});
	}
	if (action === 1) {
		counterRef.n++;
		return addChipToPane(state, pickLeaf().id, {
			id: `fuzz-add-${seed}-${counterRef.n}`,
			kind: "preview",
			title: `Tab ${counterRef.n}`,
			resourceId: `tab-${counterRef.n}`,
			closable: true,
			pending: nextRand() % 3 === 0,
		});
	}
	if (action === 2) {
		const from = pickLeaf();
		const chip = from.chips[nextRand() % from.chips.length];
		return chip ? moveChip(state, from.id, chip.id, pickLeaf().id, DROP_ZONES[nextRand() % DROP_ZONES.length]).state : state;
	}
	if (action === 3 && splitIds.length > 0) {
		const splitId = splitIds[nextRand() % splitIds.length];
		const ratio = (nextRand() % 12000) - 1000;
		const containerPx = nextRand() % 2 === 0 ? 600 + (nextRand() % 800) : undefined;
		return resizeSplit(state, splitId, ratio, containerPx);
	}
	if (action === 4) {
		const target = pickLeaf();
		const chip = target.chips[nextRand() % target.chips.length];
		return chip ? selectChip(state, target.id, chip.id) : state;
	}
	if (action === 5) {
		const target = pickLeaf();
		const chip = target.chips[nextRand() % target.chips.length];
		return chip ? reorderChip(state, target.id, chip.id, nextRand() % target.chips.length) : state;
	}
	if (action === 6) {
		const target = pickLeaf();
		const chip = target.chips[nextRand() % target.chips.length];
		return chip ? closeChip(state, target.id, chip.id) : state;
	}
	if (action === 7 && leaves.length > 1) {
		return closePane(state, pickLeaf().id);
	}
	if (action === 8) {
		return focusAdjacentPane(state, DIRS[nextRand() % DIRS.length]);
	}
	if (action === 9) {
		return runPhoneStep(state, leaves, nextRand);
	}
	const zoomed = toggleZoomPane(state, pickLeaf().id);
	return nextRand() % 4 === 0 ? deserializeLayout(serializeLayout(zoomed)) : zoomed;
}

test("stateful fuzzer: 64 seeds x 260 ops (16,640 ops) preserve all pane tree invariants", () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 260;
	let totalOps = 0;

	for (let seed = 1; seed <= SEEDS; seed++) {
		const nextRand = makeRng(seed * 7919);
		let state = createInitialLayout([defaultChatChip(`s-${seed}`), defaultFilesChip(`f-${seed}`)]);
		const counterRef = { n: 0 };

		for (let op = 0; op < OPS_PER_SEED; op++) {
			totalOps++;
			state = applyFuzzStep(state, seed, counterRef, nextRand);
			const check = validateTreeInvariants(state);
			assert.equal(check.ok, true, `seed=${seed} op=${op} violations=${check.violations.join(",")}`);
		}
	}

	assert.equal(totalOps, 16640);
});
