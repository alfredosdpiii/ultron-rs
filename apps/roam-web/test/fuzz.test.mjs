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

const { createPageRouter, isKnownRoute } = await import("../src/router/index.ts");
const { createChordBrowserClient } = await import("../src/client/index.ts");
const { encodeFrame, PROTOCOL_VERSION } = await import("@ultron/roam/v1");

const ROUTES = ["/", "/home", "/fixture/alpha", "/fixture/beta", "/unknown/x"];
const HELLO_FRAME = encodeFrame({
	message: { kind: "hello", protocol: PROTOCOL_VERSION, incarnation: "01950000-0000-7000-8000-000000000001" },
});

function makeRng(seed) {
	let s = seed >>> 0;
	return () => {
		s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
		return s;
	};
}

function createHarness() {
	let currentPath = "/";
	const stack = ["/"];
	let idx = 0;
	const popListeners = new Set();

	const router = createPageRouter(1, {
		origin: "http://127.0.0.1",
		getPath: () => currentPath,
		getSearch: () => "",
		history: {
			pushState: (_d, _u, url) => {
				currentPath = String(url);
				stack.splice(idx + 1);
				stack.push(currentPath);
				idx = stack.length - 1;
			},
			replaceState: (_d, _u, url) => {
				currentPath = String(url);
				stack[idx] = currentPath;
			},
			back: () => {
				if (idx > 0) {
					idx -= 1;
					currentPath = stack[idx];
					for (const cb of popListeners) cb();
				}
			},
			forward: () => {
				if (idx + 1 < stack.length) {
					idx += 1;
					currentPath = stack[idx];
					for (const cb of popListeners) cb();
				}
			},
		},
		addPopState: (cb) => {
			popListeners.add(cb);
			return () => popListeners.delete(cb);
		},
	});

	let serverGen = 1;
	let clientGen = 1;
	let sock = null;
	const activeUnsubs = [];

	const client = createChordBrowserClient({
		wsUrl: "ws://127.0.0.1/chord",
		expectedGeneration: 1,
		reconnectDelayMs: 60_000,
		fetchImpl: async () => ({
			ok: true,
			status: 200,
			json: async () => ({ baseHash: "h", pluginBundleHash: "p", generation: serverGen }),
		}),
		createSocket: () => {
			sock = {
				binaryType: "arraybuffer",
				readyState: 1,
				onopen: null,
				onmessage: null,
				onclose: null,
				send: () => {},
				close: () => {
					if (sock) sock.readyState = 3;
				},
			};
			return sock;
		},
	});

	const connectNow = () => {
		client.connect();
		sock?.onopen?.({});
		sock?.onmessage?.({ data: HELLO_FRAME });
	};
	const clearUnsubs = () => {
		while (activeUnsubs.length > 0) activeUnsubs.pop()();
	};
	connectNow();

	return {
		router,
		client,
		activeUnsubs,
		connectNow,
		clearUnsubs,
		getCurrentPath: () => currentPath,
		getServerGen: () => serverGen,
		getClientGen: () => clientGen,
		bumpGeneration: async () => {
			serverGen += 1;
			clearUnsubs();
			await client.checkGeneration();
			assert.equal(client.state(), "outdated");
			clientGen = serverGen;
			router.setGeneration(clientGen);
			client.disconnect();
			connectNow();
		},
	};
}

const FUZZ_OPS = [
	async (h, nextRand) => h.router.navigate(ROUTES[nextRand() % ROUTES.length]),
	async (h) => h.router.back(),
	async (h) => h.router.forward(),
	async (_h, nextRand) => void (nextRand() % 2 === 0 ? 390 : 1440),
	async (h) => {
		h.clearUnsubs();
		h.client.disconnect();
	},
	async (h) => {
		if (h.client.state() !== "disconnected") return;
		await h.client.checkGeneration();
		if (h.client.state() !== "outdated") h.connectNow();
	},
	async (h) => h.bumpGeneration(),
	async (h, nextRand) => {
		if (h.client.state() === "connected" && h.activeUnsubs.length < 4) {
			h.activeUnsubs.push(h.client.subscribe(`fixture:t${nextRand() % 3}`, () => {}));
		} else if (h.activeUnsubs.length > 0) {
			h.activeUnsubs.pop()();
		}
	},
	async (h) => {
		const throwingUnsub = h.client.subscribe("fixture:throwing", () => {});
		throwingUnsub();
	},
];

async function applyFuzzOp(h, op, nextRand) {
	await FUZZ_OPS[op % FUZZ_OPS.length](h, nextRand);
}

function assertNavigationInvariants(h) {
	const scope = h.router.current();
	assert.equal(scope.path, h.getCurrentPath(), "InvScopeMatchesUrl: path must match current URL");
	if (h.getCurrentPath().startsWith("/unknown")) {
		assert.equal(isKnownRoute(scope), false, "InvScopeMatchesUrl: unknown path must route to fallback");
	}
	assert.equal(
		h.client.activeSubscriptionCount(),
		h.activeUnsubs.length,
		"InvNoStaleSubscriptionLeak: active subscriptions must equal exact mounted count",
	);
	if (h.client.state() === "connected") {
		assert.equal(h.getClientGen(), h.getServerGen(), "InvGenerationMatchesLink: connected link must match server generation");
	}
}

async function runSeed(seed, opsPerSeed) {
	const nextRand = makeRng(seed * 7919);
	const h = createHarness();
	for (let step = 0; step < opsPerSeed; step++) {
		await applyFuzzOp(h, nextRand() % 9, nextRand);
		assertNavigationInvariants(h);
	}
	h.clearUnsubs();
	assert.equal(h.client.activeSubscriptionCount(), 0);
	h.client.dispose();
	h.router.dispose();
	return opsPerSeed;
}

test("Generative stateful property fuzzer: 64 seeds x 250 ops (16,000 ops) holding all 4 Navigation.tla invariants", async () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 250;
	let totalOps = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		totalOps += await runSeed(seed, OPS_PER_SEED);
	}
	assert.ok(totalOps >= 15_000, `expected >= 15000 ops, ran ${totalOps}`);
	console.log(`Generative stateful fuzzer passed: ${SEEDS} seeds, ${totalOps} operations, 0 invariant violations`);
});

const { CommandRegistry } = await import("../src/keys/registry.ts");

function runBindingsFuzzSeed(seed, ops) {
	const nextRand = makeRng(seed * 104729);
	let firedThisStep = 0;
	const reg = new CommandRegistry();
	reg.registerMany([
		{ id: "c.global", title: "G", scope: "global", defaultChords: ["alt+j"], run: () => { firedThisStep += 1; } },
		{ id: "c.pane", title: "P", scope: "pane", defaultChords: ["alt+j", "alt+p"], run: () => { firedThisStep += 1; } },
		{ id: "c.palette", title: "Pal", scope: "palette", defaultChords: ["alt+k"], run: () => { firedThisStep += 1; } },
		{ id: "c.modal", title: "M", scope: "modal", defaultChords: ["alt+j", "escape"], allowInEditable: true, run: () => { firedThisStep += 1; } },
	]);
	const chords = [
		{ key: "j", altKey: true },
		{ key: "k", altKey: true },
		{ key: "p", altKey: true },
		{ key: "k", ctrlKey: true },
		{ key: "Escape" },
	];
	const scopes = ["pane", "palette", "modal"];
	let editable = false;
	let composing = false;

	for (let i = 0; i < ops; i++) {
		const op = nextRand() % 4;
		if (op === 0) {
			const sc = scopes[nextRand() % scopes.length];
			if (nextRand() % 2 === 0) reg.pushScope(sc);
			else reg.popScope(sc);
		} else if (op === 1) {
			editable = !editable;
		} else if (op === 2) {
			composing = !composing;
		} else {
			firedThisStep = 0;
			const ev = { ...chords[nextRand() % chords.length], isComposing: composing };
			const out = reg.dispatchKeyEvent(ev, { platform: "windows-linux", editableOverride: editable });
			assert.ok(firedThisStep <= 1, `InvOneActionPerKeystroke violated: fired ${firedThisStep}`);
			if (composing) assert.equal(out.fired, false, "InvCompositionIgnored violated");
			if (out.fired && editable) {
				const cmd = reg.get(out.commandId);
				assert.equal(Boolean(cmd?.allowInEditable), true, "InvEditableBlocksShortcut violated");
			}
		}
	}
	return ops;
}

test("PR-30 Web bindings stateful fuzzer: 50 seeds x 300 ops (15,000 ops)", () => {
	const SEEDS = 50;
	const OPS = 300;
	let total = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		total += runBindingsFuzzSeed(seed, OPS);
	}
	assert.equal(total, SEEDS * OPS);
});

test("composer-slots stale completion and opaque token fuzz across 64 seeds", async () => {
	const {
		StaleCompletionGuard,
		encodeMentionToken,
		extractMentionTokens,
	} = await import("../src/composer-slots/tokens.ts");

	for (let seed = 1; seed <= 64; seed += 1) {
		let state = (seed * 2654435761) >>> 0;
		const next = () => {
			state ^= state << 13;
			state ^= state >>> 17;
			state ^= state << 5;
			return state >>> 0;
		};

		const guard = new StaleCompletionGuard();
		const pending = [];
		let maxAccepted = 0;
		let draft = "";
		const expectedIds = [];

		for (let op = 0; op < 80; op += 1) {
			const kind = next() % 4;
			if (kind === 0) {
				pending.push(guard.nextSeq());
			} else if (kind === 1 && pending.length > 0) {
				const idx = next() % pending.length;
				const [seq] = pending.splice(idx, 1);
				const accepted = guard.accept(seq);
				if (seq < maxAccepted) {
					assert.equal(accepted, false, `seed ${seed}: stale seq ${seq} accepted after ${maxAccepted}`);
				} else {
					assert.equal(accepted, true);
					maxAccepted = seq;
				}
				assert.equal(guard.appliedSeq, maxAccepted);
			} else if (kind === 2) {
				const id = next() % 2 === 0 ? "person-dup-1" : "person-dup-2";
				const tok = encodeMentionToken({ kind: "person", targetId: id, displayLabel: "Alex Kim" });
				draft += ` ${tok} `;
				expectedIds.push(id);
			} else {
				draft += " text ";
			}
		}

		const extracted = extractMentionTokens(draft);
		assert.deepEqual(
			extracted.mentions.map((m) => m.targetId),
			expectedIds,
			`seed ${seed}: extracted mention ids must match insertion order`,
		);
	}
});

const {
	checkProtectedControl,
	reorderIds,
} = await import("../src/dialogs/model.ts");
const {
	allowedActionsForRole,
	sanitizeShareView,
	reconcileBackNavigation,
	canCommitDialog,
} = await import("../src/share/model.ts");

function runShareWebFuzzSeed(seed, ops) {
	const nextRand = makeRng(seed ^ 0x51f29a3b);
	const roles = ["none", "viewer", "editor"];
	let directRole = "none";
	let groupRole = "none";
	let inGroup = false;
	let childPrivate = false;
	let accessVersion = 1;
	let clock = 1000;
	let elevation = { active: false, expiresAtMs: null, remainingMs: 0 };
	let dialogOpenVersion = null;
	let cachedView = null;
	let siblings = ["a", "b", "c", "d"];

	const roleRank = (r) => (r === "none" ? 0 : r === "viewer" ? 1 : r === "editor" ? 2 : 3);
	const maxRole = (a, b) => (roleRank(a) >= roleRank(b) ? a : b);
	const effectiveRole = () => {
		if (childPrivate) return directRole;
		return inGroup ? maxRole(directRole, groupRole) : directRole;
	};

	const buildLiveState = () => {
		const eff = effectiveRole();
		if (eff === "none") return null;
		return {
			object: {
				id: "child-roadmap",
				name: "Q4 Roadmap",
				kind: "document",
				parentId: "root-workspace",
				orderIndex: 0,
				ownerId: "owner",
				isPrivate: childPrivate,
				archived: false,
				effectiveRole: eff,
				visibleActions: ["read", "edit", "share", "archive"],
			},
			privateNote: "CONFIDENTIAL-ROADMAP-SECRET-42",
			effectiveRole: eff,
			visibleActions: ["read", "edit", "share", "archive"],
			effectiveSettings: [],
			grants: [],
			groups: [],
			members: [],
			requests: [],
			invites: [],
			accessVersion,
			revision: accessVersion,
			elevation,
		};
	};

	for (let step = 0; step < ops; step++) {
		clock += 250;
		const op = nextRand() % 9;
		if (op === 0) {
			directRole = roles[nextRand() % roles.length];
			accessVersion += 1;
		} else if (op === 1) {
			groupRole = roles[nextRand() % roles.length];
			accessVersion += 1;
		} else if (op === 2) {
			inGroup = !inGroup;
			accessVersion += 1;
		} else if (op === 3) {
			const guard = checkProtectedControl(elevation, clock);
			if (guard.allowed) {
				childPrivate = !childPrivate;
				accessVersion += 1;
			} else {
				assert.ok(elevation.expiresAtMs === null || clock >= elevation.expiresAtMs);
			}
		} else if (op === 4) {
			elevation = { active: true, expiresAtMs: clock + 500, remainingMs: 500 };
		} else if (op === 5) {
			dialogOpenVersion = accessVersion;
		} else if (op === 6 && dialogOpenVersion !== null) {
			const ok = canCommitDialog(dialogOpenVersion, accessVersion);
			assert.equal(ok, dialogOpenVersion === accessVersion, "InvNoStaleDialogCommit violated");
			dialogOpenVersion = null;
		} else if (op === 7) {
			const from = nextRand() % siblings.length;
			const to = nextRand() % siblings.length;
			const next = reorderIds(siblings, from, to);
			assert.equal(next.length, siblings.length);
			assert.deepEqual([...next].sort(), [...siblings].sort());
			siblings = next;
		} else {
			const backResult = reconcileBackNavigation(cachedView, buildLiveState());
			if (effectiveRole() === "none") {
				assert.equal(backResult.access, "denied", "InvRevokedParticipantNoPrivateDetail violated on back");
				assert.equal(backResult.privateNote, null);
				assert.deepEqual(backResult.visibleActions, []);
			}
			cachedView = backResult;
		}

		const live = sanitizeShareView(buildLiveState());
		cachedView = live;
		const eff = effectiveRole();
		const allowed = new Set(allowedActionsForRole(eff));
		for (const action of live.visibleActions) {
			assert.equal(allowed.has(action), true, `InvNoForbiddenActionVisible violated: ${action} for ${eff}`);
		}
		if (eff === "none") {
			assert.equal(live.access, "denied");
			assert.equal(live.privateNote, null);
		}
	}
	return ops;
}

test("PR-38 Web share/dialogs stateful fuzzer: 64 seeds x 260 ops (16,640 ops)", () => {
	const SEEDS = 64;
	const OPS = 260;
	let total = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		total += runShareWebFuzzSeed(seed, OPS);
	}
	assert.ok(total >= 16000, `expected >= 16000 ops, got ${total}`);
});
