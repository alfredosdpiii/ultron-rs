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
	createTranscriptState,
	applyStreamPart,
	applyReconnectResume,
	preserveScrollAnchor,
	setScrollPosition,
	buildSessionInfo,
} = await import("../src/stream/model.ts");
const {
	createComposerState,
	acceptClientSend,
	enqueueComposerItem,
	popNextComposerItem,
	draftKey,
	reconcileStaleDraft,
} = await import("../src/composer/model.ts");

function makeRng(seed) {
	let s = seed >>> 0;
	return () => {
		s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
		return s;
	};
}

const SEEDS = 64;
const OPS_PER_SEED = 300;
const ROLES = ["owner", "admin", "editor", "viewer", "none"];

function checkRoleInfo(sessionId, role) {
	const info = buildSessionInfo(
		{
			sessionId,
			model: "roam-pro",
			effectivePrompt: "secret Bearer sk-fuzz-9999999999",
			contextTokensUsed: 500,
			contextWindowMax: 100000,
			compactionCount: 0,
			tools: ["shell"],
			branches: ["main"],
			traceEntries: ["api_key=sk-trace-8888888888"],
		},
		role,
	);
	if (role === "viewer" || role === "none") {
		assert.equal(info.debugVisible, false, "InvDebugRedactedForUnauthorized violated");
		assert.equal(info.effectivePrompt, undefined);
		assert.equal(info.traceEntries, undefined);
		return;
	}
	assert.equal(info.effectivePrompt?.includes("sk-fuzz-9999999999"), false);
	assert.equal(info.traceEntries?.[0].includes("sk-trace-8888888888"), false);
}

function runSeed(seed) {
	const rng = makeRng(seed * 7919);
	let tr = createTranscriptState(`sess-${seed}`, "main");
	let comp = createComposerState(`sess-${seed}`, "main");
	let serverSeq = 0;
	const serverParts = [];
	const expectedFollowUp = [];
	let draftA = { key: draftKey(`sess-${seed}`, "main"), text: "", updatedAtMs: 0, version: 1 };
	const draftB = { key: draftKey(`sess-${seed}`, "alt"), text: "isolated", updatedAtMs: 1, version: 1 };

	for (let step = 0; step < OPS_PER_SEED; step++) {
		const op = rng() % 8;
		if (op === 0) {
			serverSeq += 1;
			const part = {
				sessionId: tr.sessionId,
				turnId: "turn-fuzz",
				partSeq: serverSeq,
				kind: "text_delta",
				text: `[${serverSeq}]`,
				done: false,
			};
			serverParts.push(part);
			if (tr.disconnected) continue;
			const prevTop = tr.scroll.scrollTop;
			const unpinned = !tr.scroll.pinnedToBottom;
			tr = applyStreamPart(tr, part);
			const nextScroll = preserveScrollAnchor(tr.scroll, 0, (serverSeq + 10) * 88, 360);
			if (unpinned) assert.equal(nextScroll.scrollTop, prevTop, "InvScrollAnchorPreserved violated");
			tr = { ...tr, scroll: nextScroll };
		} else if (op === 1) {
			tr = setScrollPosition(tr, 120 + (rng() % 200), 4000, 360, "anchor-1");
			assert.equal(tr.scroll.pinnedToBottom, false);
		} else if (op === 2) {
			tr = setScrollPosition(tr, 3640, 4000, 360, null);
			assert.equal(tr.scroll.pinnedToBottom, true);
		} else if (op === 3) {
			tr = { ...tr, disconnected: true };
		} else if (op === 4) {
			const sliceStart = Math.max(0, (tr.activeTurn?.lastPartSeq ?? 0) - 2);
			tr = applyReconnectResume(tr, [], serverParts.slice(sliceStart));
			assert.equal(tr.activeTurn?.text ?? "", serverParts.map((p) => p.text).join(""), "InvNoDuplicateOnReconnect violated");
		} else if (op === 5) {
			checkRoleInfo(tr.sessionId, ROLES[rng() % ROLES.length]);
		} else if (op === 6) {
			const cid = `fu-${step}`;
			const g = acceptClientSend(comp, cid);
			assert.equal(g.accepted, true);
			assert.equal(acceptClientSend(g.state, cid).accepted, false);
			comp = enqueueComposerItem(g.state, { clientId: cid, text: cid, mode: "follow-up", attachments: [] }, step);
			expectedFollowUp.push(cid);
		} else {
			const popped = popNextComposerItem(comp);
			comp = popped.state;
			if (popped.item) assert.equal(popped.item.clientId, expectedFollowUp.shift(), "InvQueueOrderPreserved violated");
			draftA = reconcileStaleDraft(draftA, { key: draftA.key, text: `v${step}`, updatedAtMs: step, version: draftA.version + (rng() % 2) });
			assert.equal(draftB.text, "isolated");
		}
	}
	return OPS_PER_SEED;
}

test("transcript stateful fuzzer across 64 seeds and 19200 ops", () => {
	let totalOps = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		totalOps += runSeed(seed);
	}
	assert.equal(totalOps, SEEDS * OPS_PER_SEED);
});
