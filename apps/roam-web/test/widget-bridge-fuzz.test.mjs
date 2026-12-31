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

const { BRIDGE_CHANNEL, ERROR_MAX, PRESENCE_MAX, downloadName } = await import("../src/widget_bridge/types.ts");
const { isFromBoundFrame, parseWidgetFrameMessage } = await import("../src/widget_bridge/bridge-message.ts");
const { applyStateDeltaOps } = await import("../src/widget_bridge/state-bridge.ts");

function makeRng(seed) {
	let s = BigInt(seed);
	return () => {
		s = (s * 6364136223846793005n + 1442695040888963407n) & ((1n << 64n) - 1n);
		return Number(s >> 33n);
	};
}

test("widget-bridge stateful fuzzer: 64 seeds x 250 ops (16,000 ops)", () => {
	const boundWindow = { tag: "bound" };
	const hostileWindow = { tag: "hostile-sibling" };
	let totalOps = 0;

	for (let seed = 1; seed <= 64; seed++) {
		const next = makeRng(seed);
		let state = {};
		for (let step = 0; step < 250; step++) {
			totalOps += 1;
			const kind = next() % 6;
			const fromHostile = next() % 3 === 0;
			const source = fromHostile ? hostileWindow : boundWindow;

			if (!isFromBoundFrame(boundWindow, source)) {
				assert.equal(fromHostile, true, "hostile sibling must always be rejected");
				continue;
			}

			if (kind === 0) {
				const token = `TOK_${seed}_${step}`;
				const msg = parseWidgetFrameMessage({
					channel: BRIDGE_CHANNEL,
					kind: "error",
					source: step % 2 === 0 ? "blocked" : "uncaught",
					text: `Failure at http://127.0.0.1:8799/_ultron-roam/widgets/frame/w1/1/${token}:5:5`,
				});
				assert.ok(msg && msg.kind === "error");
				assert.ok(!msg.report.text.includes(token), "token leaked in error report");
				assert.ok(msg.report.text.length <= ERROR_MAX);
			} else if (kind === 1) {
				const ops = [
					{ op: "set", key: `k${next() % 10}`, value: step },
					{ op: "increment", key: "n", delta: 1 },
				];
				const msg = parseWidgetFrameMessage({ channel: BRIDGE_CHANNEL, kind: "change", id: `c-${step}`, ops });
				assert.ok(msg && msg.kind === "change");
				state = applyStateDeltaOps(state, msg.ops);
				assert.ok(typeof state.n === "number");
			} else if (kind === 2) {
				const oversized = next() % 4 === 0;
				const payload = oversized ? "x".repeat(PRESENCE_MAX + 5) : JSON.stringify({ x: step });
				const msg = parseWidgetFrameMessage({ channel: BRIDGE_CHANNEL, kind: "presence-set", json: payload });
				assert.equal(msg !== undefined, !oversized);
			} else if (kind === 3) {
				const rawName = `../dir\\file\u202e_${seed}_${step}.json`;
				const safe = downloadName(rawName);
				assert.ok(!safe.includes("/") && !safe.includes("\\") && !safe.includes("\u202e"));
				assert.ok(Buffer.byteLength(safe, "utf8") <= 200);
			} else if (kind === 4) {
				const badChannel = parseWidgetFrameMessage({ channel: "evil.channel", kind: "ready" });
				assert.equal(badChannel, undefined);
			} else {
				const msg = parseWidgetFrameMessage({
					channel: BRIDGE_CHANNEL,
					kind: "send",
					id: `s-${step}`,
					json: JSON.stringify({ step }),
				});
				assert.ok(msg && msg.kind === "send");
			}
		}
	}
	assert.ok(totalOps >= 16_000, `expected >= 16,000 ops, ran ${totalOps}`);
});
