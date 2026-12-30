import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const SDK_HOST = path.resolve(WEB_ROOT, "../../packages/roam-sdk/src/host/index.ts");

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (specifier === "@ultron/roam/host") {
			return { url: pathToFileURL(SDK_HOST).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const {
	ALL_HOST_CAPABILITIES,
	HOST_BRIDGE_CHANNEL,
	HOST_BRIDGE_VERSION,
	createHostBridgeClient,
} = await import("@ultron/roam/host");

function mulberry32(seed) {
	let a = seed >>> 0;
	return () => {
		a |= 0;
		a = (a + 0x6d2b79f5) | 0;
		let t = Math.imul(a ^ (a >>> 15), 1 | a);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}

function randomSubset(rng, items) {
	return items.filter(() => rng() < 0.5);
}

function assertInvariants(snap, trustedOrigin, standalone) {
	if (standalone) {
		assert.equal(snap.mode, "standalone");
		assert.equal(snap.hostKind, "standalone");
		assert.equal(snap.capabilities.length, 0);
		assert.equal(snap.phoneRail.active, false);
		return;
	}
	if (snap.mode !== "connected") {
		assert.equal(snap.signIn.authenticated, false, "unconnected bridge must never retain host auth");
	}
	if (snap.mode === "connected") {
		assert.equal(snap.boundOrigin, trustedOrigin, "connected bridge must remain origin-bound");
	}
}

async function runStandaloneStep(client, rng, op, trustedOrigin, trustedSource) {
	const roll = Math.floor(rng() * 10);
	if (roll < 4) {
		const res = await client.requestNavigationHandoff({ href: `/w/s-${op}` });
		assert.equal(res.handled, false);
		assert.equal(res.fallback, "router");
	} else if (roll < 7) {
		const rail = client.applyPhoneRailOverride({ hidden: true, reserveLeadingPx: 20 });
		assert.equal(rail.active, false);
	} else {
		client.handleIncomingEvent({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:hello",
				sessionId: "evil",
				hostKind: "desktop-mac",
				capabilities: ["hostSignIn"],
				seq: 1,
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
	}
	assertInvariants(client.getSnapshot(), trustedOrigin, true);
}

function runHostStep(ctx, op) {
	const { client, rng, deliver, trustedOrigin, spoofedOrigin, trustedSource, spoofedSource, seed } = ctx;
	const roll = Math.floor(rng() * 10);
	const before = client.getSnapshot();

	if (roll === 0) {
		ctx.sessionCounter += 1;
		ctx.sessionId = `s-${seed}-${ctx.sessionCounter}`;
		ctx.seq = 1;
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:hello",
				sessionId: ctx.sessionId,
				hostKind: rng() < 0.5 ? "desktop-mac" : "radius-webview",
				capabilities: randomSubset(rng, ALL_HOST_CAPABILITIES),
				seq: ctx.seq,
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
	} else if (roll === 1 && ctx.sessionId) {
		ctx.seq += 1;
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:caps",
				sessionId: ctx.sessionId,
				capabilities: randomSubset(rng, ALL_HOST_CAPABILITIES),
				seq: ctx.seq,
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		if (before.mode === "connected" && before.sessionId === ctx.sessionId) {
			const afterCaps = new Set(client.getSnapshot().capabilities);
			for (const prevCap of before.capabilities) {
				assert.ok(afterCaps.has(prevCap), `capability monotonicity violated for ${prevCap}`);
			}
		}
	} else if (roll === 2) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:signIn",
				sessionId: ctx.sessionId ?? "s-none",
				accountId: "spoofed-acct",
			},
			origin: rng() < 0.5 ? spoofedOrigin : trustedOrigin,
			source: rng() < 0.5 ? spoofedSource : null,
		});
		const after = client.getSnapshot();
		assert.equal(after.signIn.accountId, before.signIn.accountId);
		assert.equal(after.signIn.authenticated, before.signIn.authenticated);
		assert.equal(after.mode, before.mode);
	} else if (roll === 3) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:bogusOpcode",
				sessionId: ctx.sessionId ?? "s-none",
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		const after = client.getSnapshot();
		assert.equal(after.mode, before.mode);
		assert.equal(after.signIn.authenticated, before.signIn.authenticated);
		assert.equal(after.phoneRail.revision, before.phoneRail.revision);
	} else if (roll === 4 && ctx.sessionId) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:signIn",
				sessionId: ctx.sessionId,
				accountId: `acct-${seed}-${op}`,
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		if (!before.capabilities.includes("hostSignIn") || before.mode !== "connected") {
			assert.equal(client.getSnapshot().signIn.authenticated, before.signIn.authenticated);
		}
	} else if (roll === 5 && ctx.sessionId) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: rng() < 0.5 ? "host:revoke" : "host:signOut",
				sessionId: ctx.sessionId,
				reason: "fuzz-revoke",
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		if (before.mode === "connected" && before.capabilities.includes("hostSignIn")) {
			const after = client.getSnapshot();
			assert.equal(after.signIn.authenticated, false);
			assert.equal(after.signIn.accountId, null);
			assert.equal(ctx.activeToken, null);
		}
	} else if (roll === 6 && ctx.sessionId) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:phoneRail",
				sessionId: ctx.sessionId,
				override: rng() < 0.3 ? null : { hidden: rng() < 0.4, reserveLeadingPx: Math.floor(rng() * 80) },
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		if (!before.capabilities.includes("phoneRailOverride") || before.mode !== "connected") {
			assert.equal(client.getSnapshot().phoneRail.revision, before.phoneRail.revision);
		}
	} else if (roll === 7 && ctx.sessionId) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:disconnect",
				sessionId: ctx.sessionId,
				reason: "fuzz-disconnect",
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
		if (before.mode === "connected") {
			const after = client.getSnapshot();
			assert.equal(after.mode, "disconnected");
			assert.equal(after.signIn.authenticated, false);
			assert.equal(after.phoneRail.active, false);
			assert.equal(ctx.activeToken, null);
			ctx.sessionId = null;
		}
	} else if (roll === 8 && ctx.sessionId) {
		deliver({
			data: {
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "host:navigate",
				sessionId: ctx.sessionId,
				href: `/w/route-${op}`,
			},
			origin: trustedOrigin,
			source: trustedSource,
		});
	} else {
		client.notifyRoute(`/p/${op}`);
	}

	assertInvariants(client.getSnapshot(), trustedOrigin, false);
}

async function runSeed(seed, opsPerSeed) {
	const rng = mulberry32(seed * 2654435761);
	const standalone = seed % 8 === 0;
	const trustedOrigin = "https://trusted.host.local";
	const spoofedOrigin = "https://spoofed.host.local";
	const trustedSource = { id: `host-${seed}` };
	const spoofedSource = { id: `spoof-${seed}` };

	let deliver = null;
	const ctx = {
		seed,
		rng,
		trustedOrigin,
		spoofedOrigin,
		trustedSource,
		spoofedSource,
		sessionCounter: 0,
		sessionId: null,
		seq: 0,
		activeToken: standalone ? "page-local-token" : null,
		client: null,
		deliver: null,
	};

	const transport = standalone
		? null
		: {
				expectedSource: trustedSource,
				initialOrigin: trustedOrigin,
				postMessage() {},
				subscribe(fn) {
					deliver = fn;
					return () => {
						deliver = null;
					};
				},
			};

	ctx.client = createHostBridgeClient({
		transport,
		standalone,
		onSignInChange: (s) => {
			if (s.authenticated) ctx.activeToken = `host-custody:${s.accountId}`;
		},
		onRevoke: () => {
			ctx.activeToken = null;
		},
	});
	ctx.deliver = (event) => deliver?.(event);

	for (let op = 0; op < opsPerSeed; op++) {
		if (standalone) {
			await runStandaloneStep(ctx.client, rng, op, trustedOrigin, trustedSource);
		} else {
			runHostStep(ctx, op);
		}
	}

	ctx.client.dispose();
	assert.equal(ctx.client.getSnapshot().signIn.authenticated, false);
	return opsPerSeed;
}

test("stateful property fuzzer: >=64 seeds, >=16000 randomized host-bridge operations", async () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 300;
	let totalOps = 0;
	for (let seed = 1; seed <= SEEDS; seed++) {
		totalOps += await runSeed(seed, OPS_PER_SEED);
	}
	assert.ok(totalOps >= 16000, `expected >= 16000 ops, got ${totalOps}`);
	assert.equal(totalOps, SEEDS * OPS_PER_SEED);
});
