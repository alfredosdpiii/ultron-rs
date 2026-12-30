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
	HOST_BRIDGE_CHANNEL,
	HOST_BRIDGE_VERSION,
	createHostBridgeClient,
	parseHostToPageMessage,
	mergeCapabilitiesMonotonic,
	normalizeOrigin,
} = await import("@ultron/roam/host");

function createMockTransport(expectedOrigin = "https://host.roam.test") {
	const hostWindow = { kind: "trusted-host-window" };
	const sent = [];
	let listener = null;
	const transport = {
		expectedSource: hostWindow,
		initialOrigin: expectedOrigin,
		postMessage(message, targetOrigin) {
			sent.push({ message, targetOrigin });
		},
		subscribe(fn) {
			listener = fn;
			return () => {
				listener = null;
			};
		},
	};
	return {
		hostWindow,
		sent,
		transport,
		deliver(data, origin = expectedOrigin, source = hostWindow) {
			assert.ok(listener, "transport must be subscribed");
			listener({ data, origin, source });
		},
	};
}

test("standalone browser mode degrades deterministically with zero errors", async () => {
	const client = createHostBridgeClient({ standalone: true, initialRoute: "/host-bridge" });
	const snap = client.getSnapshot();
	assert.equal(client.isStandalone(), true);
	assert.equal(snap.mode, "standalone");
	assert.equal(snap.hostKind, "standalone");
	assert.equal(snap.signIn.custody, "page");
	assert.equal(snap.phoneRail.active, false);

	const handoff = await client.requestNavigationHandoff({ href: "/sessions" });
	assert.deepEqual(handoff, {
		handled: false,
		fallback: "router",
		resolvedHref: "/sessions",
		reason: "standalone",
	});

	const rail = client.applyPhoneRailOverride({ hidden: true, reserveLeadingPx: 44 });
	assert.equal(rail.active, false);
	client.notifyRoute("/files");
	assert.equal(client.getSnapshot().lastRoute, "/files");
	client.dispose();
});

test("capability negotiation is monotonic per session and binds desktop/radius hosts", () => {
	const { transport, sent, deliver } = createMockTransport("https://desktop.roam.test");
	const client = createHostBridgeClient({ transport, initialRoute: "/host-bridge" });

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:hello",
		sessionId: "sess-mac-1",
		hostKind: "desktop-mac",
		capabilities: ["hostSignIn", "navigationHandoff"],
		seq: 1,
	});

	let snap = client.getSnapshot();
	assert.equal(snap.mode, "connected");
	assert.equal(snap.hostKind, "desktop-mac");
	assert.equal(snap.boundOrigin, "https://desktop.roam.test");
	assert.deepEqual(snap.capabilities, ["hostSignIn", "navigationHandoff"]);
	assert.equal(sent.length, 1);
	assert.equal(sent[0].message.type, "page:ready");
	assert.equal(sent[0].targetOrigin, "https://desktop.roam.test");

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:caps",
		sessionId: "sess-mac-1",
		capabilities: ["phoneRailOverride"],
		seq: 2,
	});
	snap = client.getSnapshot();
	assert.deepEqual(snap.capabilities, ["hostSignIn", "navigationHandoff", "phoneRailOverride"]);

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:caps",
		sessionId: "sess-mac-1",
		capabilities: ["clipboard"],
		seq: 1,
	});
	assert.equal(client.hasCapability("clipboard"), false);
	client.dispose();
});

test("source-window and origin binding rejects spoofed sibling frames with zero state mutation", () => {
	const { transport, deliver } = createMockTransport("https://radius.roam.test");
	const client = createHostBridgeClient({ transport });

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:hello",
		sessionId: "sess-rad-1",
		hostKind: "radius-webview",
		capabilities: ["hostSignIn", "phoneRailOverride"],
		seq: 1,
	});

	assert.equal(client.getSnapshot().mode, "connected");
	const spoofedSibling = { kind: "evil-sibling-iframe" };
	const before = client.getSnapshot();

	deliver(
		{
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "host:signIn",
			sessionId: "sess-rad-1",
			accountId: "attacker@evil.test",
		},
		"https://radius.roam.test",
		spoofedSibling,
	);
	deliver(
		{
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "host:signIn",
			sessionId: "sess-rad-1",
			accountId: "attacker@evil.test",
		},
		"https://evil.example",
	);
	deliver(
		{
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "host:phoneRail",
			sessionId: "sess-rad-1",
			override: { hidden: true },
		},
		"null",
	);

	const after = client.getSnapshot();
	assert.equal(after.signIn.authenticated, false);
	assert.equal(after.signIn.accountId, null);
	assert.equal(after.phoneRail.active, before.phoneRail.active);
	assert.equal(after.rejectedSpoofedCount, 3);
	client.dispose();
});

test("unknown, malformed, and unnegotiated-capability messages are safely ignored", () => {
	const { transport, deliver } = createMockTransport("https://radius.roam.test");
	const client = createHostBridgeClient({ transport });

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:hello",
		sessionId: "sess-1",
		hostKind: "radius-webview",
		capabilities: ["navigationHandoff"],
		seq: 1,
	});

	deliver({ channel: HOST_BRIDGE_CHANNEL, version: 99, type: "host:signIn", sessionId: "sess-1", accountId: "a" });
	deliver({ channel: HOST_BRIDGE_CHANNEL, version: HOST_BRIDGE_VERSION, type: "host:unknownOp", sessionId: "sess-1" });
	deliver("not-an-object");
	deliver({ channel: HOST_BRIDGE_CHANNEL, version: HOST_BRIDGE_VERSION, type: "host:signIn", sessionId: "sess-1", accountId: "u1" });
	deliver({ channel: HOST_BRIDGE_CHANNEL, version: HOST_BRIDGE_VERSION, type: "host:phoneRail", sessionId: "sess-1", override: { hidden: true } });

	const snap = client.getSnapshot();
	assert.equal(snap.signIn.authenticated, false);
	assert.equal(snap.phoneRail.active, false);
	assert.equal(snap.ignoredUnknownCount, 5);
	client.dispose();
});

test("host-kept sign-in revocation propagates immediately on signOut, revoke, and disconnect", () => {
	const { transport, deliver } = createMockTransport("https://desktop.roam.test");
	const revocations = [];
	const client = createHostBridgeClient({
		transport,
		onRevoke: (reason, prev) => revocations.push({ reason, prev }),
	});

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:hello",
		sessionId: "sess-auth-1",
		hostKind: "desktop-mac",
		capabilities: ["hostSignIn"],
		seq: 1,
	});
	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:signIn",
		sessionId: "sess-auth-1",
		accountId: "acct-alice",
	});
	assert.equal(client.getSnapshot().signIn.authenticated, true);
	assert.equal(client.getSnapshot().signIn.accountId, "acct-alice");

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:revoke",
		sessionId: "sess-auth-1",
		reason: "token-expired",
	});
	assert.equal(client.getSnapshot().signIn.authenticated, false);
	assert.equal(client.getSnapshot().signIn.accountId, null);
	assert.equal(client.getSnapshot().signIn.revokedReason, "token-expired");
	assert.deepEqual(revocations[0], { reason: "token-expired", prev: "acct-alice" });

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:signIn",
		sessionId: "sess-auth-1",
		accountId: "acct-bob",
	});
	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:disconnect",
		sessionId: "sess-auth-1",
		reason: "shell-closed",
	});
	assert.equal(client.getSnapshot().mode, "disconnected");
	assert.equal(client.getSnapshot().signIn.authenticated, false);
	assert.equal(client.getSnapshot().signIn.accountId, null);
	assert.deepEqual(revocations[1], { reason: "shell-closed", prev: "acct-bob" });
	client.dispose();
});

test("navigation handoff, phone rail override, and RPC correlation work end-to-end", async () => {
	const { transport, sent, deliver } = createMockTransport("https://radius.roam.test");
	const navigated = [];
	const client = createHostBridgeClient({
		transport,
		onHostNavigate: (href, replace) => navigated.push({ href, replace }),
	});

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:hello",
		sessionId: "sess-rpc-1",
		hostKind: "radius-webview",
		capabilities: ["navigationHandoff", "phoneRailOverride", "externalOpen", "clipboard"],
		seq: 1,
	});

	assert.equal(client.getSnapshot().mode, "connected");
	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:phoneRail",
		sessionId: "sess-rpc-1",
		override: {
			hidden: false,
			reserveLeadingPx: 52,
			reserveTrailingPx: 16,
			safeAreaBottomPx: 24,
			customItems: [{ id: "sessions", label: "Sessions", href: "/sessions" }],
		},
	});
	assert.equal(client.getSnapshot().phoneRail.active, true);
	assert.equal(client.getSnapshot().phoneRail.reserveLeadingPx, 52);
	assert.equal(client.getSnapshot().phoneRail.customItems?.length, 1);

	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:navigate",
		sessionId: "sess-rpc-1",
		href: "/files",
		replace: true,
	});
	assert.deepEqual(navigated, [{ href: "/files", replace: true }]);

	const handoffPromise = client.requestNavigationHandoff({ href: "/subagents", target: "new-window" });
	const rpcMsg = sent[sent.length - 1].message;
	assert.equal(rpcMsg.type, "page:rpcRequest");
	assert.equal(rpcMsg.method, "navigation.handoff");
	deliver({
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		type: "host:rpcResponse",
		sessionId: "sess-rpc-1",
		rpcId: rpcMsg.rpcId,
		ok: true,
		result: { handled: true, resolvedHref: "/subagents" },
	});
	const handoffRes = await handoffPromise;
	assert.deepEqual(handoffRes, { handled: true, fallback: "none", resolvedHref: "/subagents" });
	assert.equal(client.getSnapshot().rpcCompletedCount, 1);

	assert.equal(parseHostToPageMessage(null), null);
	assert.equal(normalizeOrigin("javascript:alert(1)"), null);
	assert.deepEqual(mergeCapabilitiesMonotonic(["hostSignIn"], ["clipboard"]), ["hostSignIn", "clipboard"]);
	client.dispose();
});
