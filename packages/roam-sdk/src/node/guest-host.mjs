import { readFile } from "node:fs/promises";
import { registerHooks } from "node:module";
import path from "node:path";
import { performance } from "node:perf_hooks";
import readline from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";

const SDK_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const ROAM_PACKAGES = ["@earendil-works/pi-roam", "@ultron/roam"];
const V1_SUBPATHS = {
	"./v1": "src/v1/index.ts",
	"./v1/server": "src/v1/server.ts",
	"./v1/worker": "src/v1/worker.ts",
	"./v1/web": "src/v1/web.ts",
	"./v1/web/kit": "src/v1/web-kit.ts",
	"./v1/testing": "src/v1/testing.ts",
	"./v1/testing/component": "src/v1/testing-component.ts",
	"./v1/testing/register": "src/v1/testing-register.ts",
};

const REFUSAL = Object.freeze({
	DISPOSED: "disposed",
	REENTRANT: "reentrant",
	NON_SERIALIZABLE: "non-serializable",
	CANCELLED: "cancelled",
	RESERVED_NAMESPACE: "reserved-namespace",
	UNSUPPORTED_MODULE: "unsupported-module",
	REGISTRATION_ORDER: "registration-order",
	GENERATION_FENCED: "generation-fenced",
	MALFORMED_FRAME: "malformed-frame",
});

function makeRefusal(code, message) {
	const err = new Error(`${code}: ${message}`);
	err.code = code;
	return err;
}

function resolveDualName(specifier) {
	for (const pkg of ROAM_PACKAGES) {
		if (specifier === pkg) {
			throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `root specifier "${specifier}" is not exposed; use /v1*`);
		}
		if (specifier.startsWith(`${pkg}/`)) {
			const subpath = `./${specifier.slice(pkg.length + 1)}`;
			const target = V1_SUBPATHS[subpath];
			if (!target) {
				throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `subpath "${specifier}" is not a supported Roam v1 module`);
			}
			return pathToFileURL(path.resolve(SDK_ROOT, target)).href;
		}
	}
	return undefined;
}

registerHooks({
	resolve(specifier, context, nextResolve) {
		const hit = resolveDualName(specifier);
		if (hit) return { url: hit, shortCircuit: true };
		return nextResolve(specifier, context);
	},
});

function assertObjectJson(obj, seen) {
	if (seen.has(obj)) throw makeRefusal(REFUSAL.NON_SERIALIZABLE, "cyclic object");
	seen.add(obj);
	if (Array.isArray(obj)) {
		for (const item of obj) assertJson(item, seen);
		seen.delete(obj);
		return;
	}
	const proto = Object.getPrototypeOf(obj);
	if (proto !== Object.prototype && proto !== null) {
		throw makeRefusal(REFUSAL.NON_SERIALIZABLE, "non-plain object");
	}
	for (const val of Object.values(obj)) assertJson(val, seen);
	seen.delete(obj);
}

function assertJson(value, seen = new Set()) {
	if (value === null) return;
	switch (typeof value) {
		case "boolean":
		case "string":
			return;
		case "number":
			if (!Number.isFinite(value)) throw makeRefusal(REFUSAL.NON_SERIALIZABLE, "non-finite number");
			return;
		case "object":
			assertObjectJson(value, seen);
			return;
		default:
			throw makeRefusal(REFUSAL.NON_SERIALIZABLE, `unsupported type ${typeof value}`);
	}
}

function sendFrame(frame) {
	process.stdout.write(`${JSON.stringify(frame)}\n`);
}

let hostReqSeq = 0;
const pendingHostReqs = new Map();

function callHost(method, params) {
	const id = `h-${++hostReqSeq}`;
	return new Promise((resolve, reject) => {
		pendingHostReqs.set(id, { resolve, reject });
		sendFrame({ kind: "host_request", id, method, params });
	});
}

const state = {
	pluginId: null,
	pluginDir: null,
	generation: 0,
	disposed: false,
	sealed: false,
	inCallback: false,
	actions: new Map(),
	offers: new Map(),
	disposers: [],
	activeTxControllers: new Map(),
	manifest: null,
	webEntry: null,
};

function assertGuestLive(generation, controller) {
	if (state.disposed) throw makeRefusal(REFUSAL.DISPOSED, "guest host is disposed");
	if (generation !== undefined && generation !== state.generation) {
		throw makeRefusal(REFUSAL.GENERATION_FENCED, `generation ${generation} != active ${state.generation}`);
	}
	if (controller?.signal.aborted) {
		throw makeRefusal(REFUSAL.CANCELLED, "transaction cancelled");
	}
}

async function firstExistingFile(dir, candidates) {
	for (const rel of candidates) {
		const full = path.join(dir, rel);
		try {
			await readFile(full, "utf8");
			return full;
		} catch {
			continue;
		}
	}
	return null;
}

function buildPluginApi(pluginName) {
	return {
		pluginName,
		registerAction(name, handler) {
			if (state.sealed) throw makeRefusal(REFUSAL.REGISTRATION_ORDER, `late registerAction("${name}")`);
			state.actions.set(name, handler);
		},
		registerOffer(name, handler) {
			if (state.sealed) throw makeRefusal(REFUSAL.REGISTRATION_ORDER, `late registerOffer("${name}")`);
			state.offers.set(name, handler);
		},
		onDispose(fn) {
			state.disposers.push(fn);
		},
	};
}

async function readValidatedManifest(pluginDir) {
	const rawManifest = await readFile(path.join(pluginDir, "plugin.json"), "utf8");
	const manifest = JSON.parse(rawManifest);
	const name = manifest.name;
	if (typeof name !== "string" || name === "pi" || name.startsWith("pi.")) {
		throw makeRefusal(REFUSAL.RESERVED_NAMESPACE, `reserved plugin name "${String(name)}"`);
	}
	return manifest;
}

async function handleLoadPlugin(params) {
	if (state.disposed) throw makeRefusal(REFUSAL.DISPOSED, "guest host already disposed");
	const pluginDir = path.resolve(params.pluginDir);
	const manifest = await readValidatedManifest(pluginDir);
	state.pluginId = params.pluginId ?? manifest.name;
	state.pluginDir = pluginDir;
	state.generation = params.generation ?? 1;
	state.manifest = manifest;
	state.actions.clear();
	state.offers.clear();
	state.sealed = false;

	const entryPath = await firstExistingFile(pluginDir, ["plugin.mjs", "plugin.js", "plugin.ts"]);
	if (!entryPath) {
		throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `no plugin entrypoint found in ${pluginDir}`);
	}
	const mod = await import(`${pathToFileURL(entryPath).href}?gen=${state.generation}`);
	if (!(mod.register instanceof Function)) {
		throw makeRefusal(REFUSAL.REGISTRATION_ORDER, "plugin entrypoint must export register(api)");
	}
	const ret = mod.register(buildPluginApi(manifest.name));
	state.sealed = true;
	if (ret !== null && typeof ret === "object" && "then" in ret) {
		throw makeRefusal(REFUSAL.REGISTRATION_ORDER, "register(api) must be synchronous");
	}
	state.webEntry = await firstExistingFile(pluginDir, ["web.mjs", "web.js", "web.tsx", "web.ts"]);
	return {
		pluginId: state.pluginId,
		generation: state.generation,
		manifest,
		actions: Array.from(state.actions.keys()),
		offers: Array.from(state.offers.keys()),
		hasWeb: state.webEntry !== null,
		webEntry: state.webEntry,
	};
}

function makeTxContext(txId, generation, controller) {
	return {
		txId,
		generation,
		signal: controller.signal,
		async read(key) {
			assertGuestLive(generation, controller);
			const res = await callHost("bridge_read", { txId, generation, key });
			assertGuestLive(generation, controller);
			return res?.value ?? null;
		},
		async call(op, args) {
			assertGuestLive(generation, controller);
			assertJson(args);
			const res = await callHost("bridge_call", { txId, generation, op, args });
			assertGuestLive(generation, controller);
			return res;
		},
		async invokeOffer(offerName, payload) {
			assertGuestLive(generation, controller);
			assertJson(payload);
			const offer = state.offers.get(offerName);
			if (!offer) throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `unknown offer "${offerName}"`);
			const out = await offer(payload, { txId, generation, signal: controller.signal });
			assertGuestLive(generation, controller);
			assertJson(out);
			return out;
		},
	};
}

async function runHandler(handlerMap, key, params) {
	const { txId, generation, payload } = params;
	if (state.inCallback) {
		throw makeRefusal(REFUSAL.REENTRANT, "reentrant callback invocation rejected");
	}
	assertGuestLive(generation, null);
	assertJson(payload ?? null);
	const handler = handlerMap.get(key);
	if (!handler) throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `unknown handler "${key}"`);

	const controller = new AbortController();
	state.activeTxControllers.set(txId, controller);
	state.inCallback = true;
	try {
		const ctx = makeTxContext(txId, generation, controller);
		const result = await handler(payload ?? null, ctx);
		assertGuestLive(generation, controller);
		assertJson(result ?? null);
		return { result: result ?? null };
	} finally {
		state.inCallback = false;
		state.activeTxControllers.delete(txId);
	}
}

async function handleBenchIpc(params) {
	const iterations = Number(params.iterations ?? 2000);
	const generation = params.generation ?? state.generation;
	const txId = params.txId ?? 0;
	const samples = [];
	for (let i = 0; i < iterations; i++) {
		const t0 = performance.now();
		if ((i & 1) === 0) {
			await callHost("bridge_read", { txId, generation, key: "bench_counter" });
		} else {
			await callHost("bridge_call", { txId, generation, op: "set", args: { key: "bench_counter", value: i } });
		}
		samples.push(performance.now() - t0);
	}
	const sorted = [...samples].sort((a, b) => a - b);
	const pick = (q) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * q))];
	const mean = samples.reduce((acc, v) => acc + v, 0) / Math.max(1, samples.length);
	return {
		iterations,
		minMs: sorted[0] ?? 0,
		p50Ms: pick(0.5),
		p95Ms: pick(0.95),
		p99Ms: pick(0.99),
		maxMs: sorted[sorted.length - 1] ?? 0,
		meanMs: mean,
	};
}

function handleDispose() {
	state.disposed = true;
	for (const ctl of state.activeTxControllers.values()) ctl.abort();
	state.activeTxControllers.clear();
	for (const fn of state.disposers) {
		try {
			fn();
		} catch {
			continue;
		}
	}
	return { disposed: true };
}

async function dispatchRequest(msg) {
	const { method, params = {} } = msg;
	switch (method) {
		case "ping":
			return { pong: true, pid: process.pid, generation: state.generation };
		case "load_plugin":
			return await handleLoadPlugin(params);
		case "invoke_action":
			return await runHandler(state.actions, params.action, params);
		case "invoke_offer":
			return await runHandler(state.offers, params.offer, params);
		case "cancel_tx": {
			const ctl = state.activeTxControllers.get(params.txId);
			if (ctl) ctl.abort();
			return { cancelled: Boolean(ctl), txId: params.txId };
		}
		case "bench_ipc":
			return await handleBenchIpc(params);
		case "dispose":
			return handleDispose();
		default:
			throw makeRefusal(REFUSAL.UNSUPPORTED_MODULE, `unknown guest method "${String(method)}"`);
	}
}

function handleHostResponse(msg) {
	const waiter = pendingHostReqs.get(msg.id);
	if (!waiter) return;
	pendingHostReqs.delete(msg.id);
	if (msg.ok) {
		waiter.resolve(msg.result);
	} else {
		const code = msg.error?.code ?? "unknown";
		waiter.reject(makeRefusal(code, msg.error?.message ?? "host rejected request"));
	}
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
	if (!line.trim()) return;
	let msg;
	try {
		msg = JSON.parse(line);
	} catch (err) {
		sendFrame({
			kind: "guest_response",
			id: null,
			ok: false,
			error: { code: REFUSAL.MALFORMED_FRAME, message: String(err) },
		});
		return;
	}
	if (msg.kind === "host_response") {
		handleHostResponse(msg);
		return;
	}
	if (msg.kind === "guest_request") {
		dispatchRequest(msg)
			.then((result) => {
				sendFrame({ kind: "guest_response", id: msg.id, ok: true, result });
			})
			.catch((err) => {
				sendFrame({
					kind: "guest_response",
					id: msg.id,
					ok: false,
					error: {
						code: typeof err?.code === "string" ? err.code : "internal",
						message: err instanceof Error ? err.message : String(err),
					},
				});
			});
	}
});
