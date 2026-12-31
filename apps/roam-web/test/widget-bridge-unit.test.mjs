import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const SDK_V1 = path.resolve(WEB_ROOT, "../../packages/roam-sdk/src/v1/index.ts");

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (specifier === "@ultron/roam/v1") {
			return { url: pathToFileURL(SDK_V1).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const {
	BRIDGE_CHANNEL,
	ERROR_MAX,
	PRESENCE_MAX,
	PRESENCE_MS,
	RUN_VALUE_MAX,
	SEND_MAX,
	STATE_OPS_MAX,
	downloadName,
	withinSend,
} = await import("../src/widget_bridge/types.ts");
const { isFromBoundFrame, parseWidgetFrameMessage, redactWidgetUrl } = await import(
	"../src/widget_bridge/bridge-message.ts"
);
const { applyStateDeltaOps } = await import("../src/widget_bridge/state-bridge.ts");
const { PresenceThrottle, tagPresenceMe } = await import("../src/widget_bridge/presence.ts");

test("parseWidgetFrameMessage enforces channel, bounds, and redaction", () => {
	assert.equal(parseWidgetFrameMessage(null), undefined);
	assert.equal(parseWidgetFrameMessage({ channel: "wrong", kind: "ready" }), undefined);
	assert.deepEqual(parseWidgetFrameMessage({ channel: BRIDGE_CHANNEL, kind: "ready" }), { kind: "ready" });

	const errMsg = parseWidgetFrameMessage({
		channel: BRIDGE_CHANNEL,
		kind: "error",
		source: "blocked",
		text: "CSP blocked http://127.0.0.1:8799/_ultron-roam/widgets/frame/w1/1/SECRET_TOKEN_123",
	});
	assert.ok(errMsg && errMsg.kind === "error");
	assert.equal(errMsg.report.kind, "blocked");
	assert.ok(!errMsg.report.text.includes("SECRET_TOKEN_123"));
	assert.ok(errMsg.report.text.includes("widget"));

	const hugeErr = parseWidgetFrameMessage({
		channel: BRIDGE_CHANNEL,
		kind: "error",
		source: "uncaught",
		text: "x".repeat(ERROR_MAX + 300),
	});
	assert.ok(hugeErr && hugeErr.kind === "error");
	assert.equal(hugeErr.report.text.length, ERROR_MAX);

	const bigAnswer = parseWidgetFrameMessage({
		channel: BRIDGE_CHANNEL,
		kind: "answer",
		id: "ask-1",
		ok: true,
		json: "a".repeat(RUN_VALUE_MAX + 1),
	});
	assert.ok(bigAnswer && bigAnswer.kind === "answer" && !bigAnswer.answer.ok);

	assert.equal(
		parseWidgetFrameMessage({
			channel: BRIDGE_CHANNEL,
			kind: "presence-set",
			json: "p".repeat(PRESENCE_MAX + 1),
		}),
		undefined,
	);

	const validChange = parseWidgetFrameMessage({
		channel: BRIDGE_CHANNEL,
		kind: "change",
		id: "c1",
		ops: [{ op: "set", key: "count", value: 3 }],
	});
	assert.ok(validChange && validChange.kind === "change");
	assert.equal(validChange.ops.length, 1);

	const tooManyOps = Array.from({ length: STATE_OPS_MAX + 1 }, (_, i) => ({
		op: "set",
		key: `k${i}`,
		value: i,
	}));
	assert.equal(parseWidgetFrameMessage({ channel: BRIDGE_CHANNEL, kind: "change", id: "c2", ops: tooManyOps }), undefined);

	const dl = parseWidgetFrameMessage({
		channel: BRIDGE_CHANNEL,
		kind: "download",
		id: "d1",
		file: new Blob(["hello"], { type: "text/plain" }),
		name: "../evil/\u202ereport.csv",
	});
	assert.ok(dl && dl.kind === "download");
	assert.ok(!dl.name.includes("/"));
	assert.ok(!dl.name.includes("\u202e"));
	assert.ok(dl.name.endsWith(".csv"));
});

test("isFromBoundFrame strictly verifies contentWindow identity", () => {
	const realWin = { id: "real" };
	const siblingWin = { id: "evil-sibling" };
	assert.equal(isFromBoundFrame(realWin, realWin), true);
	assert.equal(isFromBoundFrame(realWin, siblingWin), false);
	assert.equal(isFromBoundFrame(null, realWin), false);
	assert.equal(isFromBoundFrame(realWin, null), false);
});

test("downloadName, withinSend, and redactWidgetUrl enforce safety invariants", () => {
	assert.equal(downloadName("...   ..."), "download");
	assert.equal(downloadName("a/b\\c:d*e?f.txt"), "a_b_c_d_e_f.txt");
	assert.equal(withinSend("a".repeat(SEND_MAX)), true);
	assert.equal(withinSend("a".repeat(SEND_MAX + 1)), false);
	const redacted = redactWidgetUrl(
		"Error at http://127.0.0.1:8799/_ultron-roam/widgets/frame/myw/2/TOK_ABC:9:2",
		"http://127.0.0.1:8799/_ultron-roam/widgets/frame/myw/2/TOK_ABC",
	);
	assert.equal(redacted, "Error at widget:9:2");
});

test("applyStateDeltaOps converges across set, increment, merge, delete", () => {
	const s1 = applyStateDeltaOps({}, [
		{ op: "set", key: "count", value: 1 },
		{ op: "increment", key: "count", delta: 4 },
		{ op: "merge", values: { a: "x", b: true } },
		{ op: "delete", key: "b" },
	]);
	assert.deepEqual(s1, { count: 5, a: "x" });
});

test("PresenceThrottle enforces PRESENCE_MS=100 throttle and latest-wins coalescing", async () => {
	assert.equal(PRESENCE_MS, 100);
	const flushed = [];
	let clock = 1_000;
	const throttle = new PresenceThrottle((json) => flushed.push(json), 100, () => clock);

	throttle.submit({ cursor: 1 });
	assert.equal(flushed.length, 1);
	assert.equal(flushed[0], '{"cursor":1}');

	clock = 1_010;
	throttle.submit({ cursor: 2 });
	clock = 1_020;
	throttle.submit({ cursor: 3 });
	assert.equal(flushed.length, 1, "burst within 100ms must coalesce");

	clock = 1_120;
	throttle.flush();
	assert.equal(flushed.length, 2);
	assert.equal(flushed[1], '{"cursor":3}');
	throttle.dispose();

	const tagged = tagPresenceMe(
		[
			{ frame: "f1", principal: "alice", name: "Alice", since: 1, visible: true, value: null },
			{ frame: "f2", principal: "bob", name: "Bob", since: 2, visible: true, value: null },
		],
		"f1",
	);
	assert.equal(tagged[0].me, true);
	assert.equal(tagged[1].me, false);
});
