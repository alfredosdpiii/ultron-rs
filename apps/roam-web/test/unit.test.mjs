import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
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
	"@earendil-works/pi-roam/v1": path.join(SDK_V1, "index.ts"),
	"@earendil-works/pi-roam/v1/web": path.join(SDK_V1, "web.ts"),
	"@earendil-works/pi-roam/v1/web/kit": path.join(SDK_V1, "web-kit.ts"),
};

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (Object.prototype.hasOwnProperty.call(ALIASES, specifier)) {
			return { url: pathToFileURL(ALIASES[specifier]).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const { createPageRouter, parseRouteScope, isKnownRoute, formatRouteTargetUrl } = await import(
	"../src/router/index.ts"
);
const { createCssRegistry, resolveHostModule, verifySingletonPeers, DisallowedHostImportError, WEB_MODULES } =
	await import("../src/assets/index.ts");
const { createPageEngines, PatternCache } = await import("../src/engines/index.ts");
const { createTranslator, SHELL_MESSAGES } = await import("../src/i18n_hook/index.ts");
const { registerPwaShell } = await import("../src/pwa/index.ts");
const { createChordBrowserClient, CHORD_SUBPROTOCOL } = await import("../src/client/index.ts");
const { createGenerationController, buildPluginBundleUrl } = await import("../src/generation/index.ts");
const { encodeFrame, PROTOCOL_VERSION } = await import("@ultron/roam/v1");

test("URL round trips, RouteScope parsing, and unknown view detection", () => {
	assert.deepEqual(parseRouteScope("/", 1), { kind: "root", path: "/", generation: 1 });
	assert.deepEqual(parseRouteScope("/home", 2), { kind: "home", path: "/home", generation: 2 });
	assert.deepEqual(parseRouteScope("/arrival", 2), { kind: "arrival", path: "/arrival", generation: 2 });
	assert.deepEqual(parseRouteScope("/fixture/alpha", 3, "?modal=settings"), {
		kind: "workspace",
		workspaceId: "alpha",
		path: "/fixture/alpha",
		modalQuery: "settings",
		generation: 3,
	});
	assert.equal(isKnownRoute(parseRouteScope("/fixture/alpha", 1)), true);
	assert.equal(isKnownRoute(parseRouteScope("/fixture/beta", 1)), true);
	assert.equal(isKnownRoute(parseRouteScope("/unknown/does-not-exist", 1)), false);
	assert.equal(formatRouteTargetUrl({ path: "/fixture/beta/", modalQuery: "info" }), "/fixture/beta?modal=info");
});

function makeHistoryEnv() {
	let currentPath = "/";
	const stack = ["/"];
	let idx = 0;
	const popListeners = new Set();
	return {
		origin: "http://127.0.0.1:8080",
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
	};
}

test("Router works with Navigation API and gracefully falls back to History API", () => {
	const historyRouter = createPageRouter(1, makeHistoryEnv());
	assert.equal(historyRouter.isUsingNavigationApi(), false);
	historyRouter.navigate("/fixture/alpha");
	assert.equal(historyRouter.current().workspaceId, "alpha");
	historyRouter.navigate("/fixture/beta");
	assert.equal(historyRouter.current().workspaceId, "beta");
	historyRouter.back();
	assert.equal(historyRouter.current().workspaceId, "alpha");
	historyRouter.forward();
	assert.equal(historyRouter.current().workspaceId, "beta");
	historyRouter.dispose();

	let navUrl = "/";
	const navRouter = createPageRouter(1, {
		origin: "http://127.0.0.1:8080",
		getPath: () => navUrl,
		getSearch: () => "",
		navigation: {
			navigate: (url) => {
				navUrl = url;
				return {};
			},
			back: () => ({}),
			forward: () => ({}),
			addEventListener: () => {},
			removeEventListener: () => {},
		},
	});
	assert.equal(navRouter.isUsingNavigationApi(), true);
	navRouter.navigate("/fixture/alpha");
	assert.equal(navRouter.current().path, "/fixture/alpha");
	navRouter.dispose();
});

test("Singleton peer deduplication and typed host import restrictions", () => {
	const ok = verifySingletonPeers(WEB_MODULES.react, WEB_MODULES["react-dom"], WEB_MODULES["@ultron/roam/v1/web"]);
	assert.equal(ok.singletonOk, true);
	assert.equal(ok.reactMatch, true);
	assert.equal(ok.reactDomMatch, true);
	assert.equal(ok.sdkWebMatch, true);

	const dup = verifySingletonPeers({}, WEB_MODULES["react-dom"], WEB_MODULES["@ultron/roam/v1/web"]);
	assert.equal(dup.singletonOk, false);
	assert.equal(dup.reactMatch, false);

	assert.equal(resolveHostModule("react"), WEB_MODULES.react);
	assert.throws(() => resolveHostModule("left-pad"), (err) => {
		assert.ok(err instanceof DisallowedHostImportError);
		assert.equal(err.specifier, "left-pad");
		return true;
	});
});

test("Content-hashed lazy CSS registry ref-counts and disposes cleanly on generation swap", () => {
	const css = createCssRegistry();
	const h1 = css.loadFacetCss("hash-a", "/assets/a.css", 1);
	const h2 = css.loadFacetCss("hash-a", "/assets/a.css", 1);
	const h3 = css.loadFacetCss("hash-b", "/assets/b.css", 2);
	assert.equal(css.activeCount(), 2);

	h1.dispose();
	assert.equal(css.activeCount(), 2);
	h2.dispose();
	assert.equal(css.activeCount(), 1);
	assert.deepEqual(css.activeHashes(), ["hash-b"]);

	const removed = css.disposeGenerationCss(2);
	assert.equal(removed, 1);
	assert.equal(css.activeCount(), 0);
	h3.dispose();
});

test("Page engines: markdown, code tokenizer with PatternCache LRU, and pele retry-after-failure + fallback", async () => {
	const cache = new PatternCache(2);
	cache.set("a", /a/g);
	cache.set("b", /b/g);
	cache.get("a");
	cache.set("c", /c/g);
	assert.equal(cache.has("b"), false);
	assert.equal(cache.has("a"), true);
	assert.equal(cache.has("c"), true);

	let attempts = 0;
	const errors = [];
	const engines = createPageEngines({
		loadPele: async () => {
			attempts += 1;
			if (attempts === 1) throw new Error("transient pele load error");
			return { renderSvg: (src) => `<svg data-pele="1">${src}</svg>` };
		},
		onEngineError: (err) => errors.push(err),
	});

	const html = await engines.markdown.renderHtml("# Hello **Roam**");
	assert.ok(html.includes("<h1>Hello <strong>Roam</strong></h1>"));

	assert.equal(engines.code.hasLanguage("typescript"), true);
	assert.equal(engines.code.hasLanguage("unknown-lang"), false);
	const lines = await engines.code.tokenize("const x = 42;", "ts");
	assert.equal(lines[0][0].kind, "keyword");
	assert.equal(lines[0][0].text, "const");

	const firstDiagram = await engines.diagrams.render("a -> b");
	assert.equal(firstDiagram.engine, "fallback");
	assert.equal(firstDiagram.degraded, true);
	assert.equal(errors.length, 1);

	const secondDiagram = await engines.diagrams.render("a -> b");
	assert.equal(secondDiagram.engine, "pele");
	assert.equal(secondDiagram.degraded, false);
	assert.ok(secondDiagram.svg.includes('data-pele="1"'));
});

test("i18n_hook locale fallback, interpolation, missing-key/placeholder diagnostics, and zero hardcoded strings", () => {
	const diags = [];
	const t = createTranslator(SHELL_MESSAGES, {
		locale: "fr",
		onDiagnostic: (ev) => diags.push(ev),
	});
	assert.equal(t("pi.shell.brand"), "Pi Roam");
	assert.equal(t("pi.shell.metrics.subs", { count: 3 }), "Active subscriptions: 3");

	assert.equal(t("pi.shell.metrics.subs"), "Active subscriptions: {count}");
	assert.equal(t("pi.shell.does.not.exist"), "pi.shell.does.not.exist");
	assert.equal(diags.length, 2);
	assert.equal(diags[0].kind, "missing-placeholder");
	assert.equal(diags[0].placeholder, "count");
	assert.equal(diags[1].kind, "missing-key");

	for (const rel of ["src/boot/index.tsx", "src/slots/index.tsx"]) {
		const src = readFileSync(path.join(WEB_ROOT, rel), "utf8");
		assert.equal(src.includes(">Home<"), false, `${rel} must not hardcode English JSX text`);
		assert.equal(src.includes(">Signed out<"), false, `${rel} must not hardcode English JSX text`);
	}
});

test("PWA registration, manifest check, update detection, and offline status", async () => {
	let updateCb;
	const changes = [];
	const status = await registerPwaShell({
		isOnline: () => false,
		fetchImpl: async () => ({
			ok: true,
			status: 200,
			json: async () => ({ name: "Pi Roam" }),
		}),
		serviceWorker: {
			register: async (script, opts) => {
				assert.equal(script, "/sw.js");
				assert.equal(opts.scope, "/");
				return {
					scope: "/",
					waiting: null,
					addEventListener: (_type, cb) => {
						updateCb = cb;
					},
				};
			},
		},
		onChange: (s) => changes.push(s),
	});

	assert.equal(status.registered, true);
	assert.equal(status.manifestOk, true);
	assert.equal(status.offline, true);
	assert.equal(status.updateAvailable, false);

	updateCb();
	assert.equal(changes.at(-1).updateAvailable, true);
});

test("Chord browser client: Wire v6 subprotocol, ref-counted subscriptions, old-tab reload, disconnect/resume, disposal", async () => {
	const sentFrames = [];
	let lastSocket;
	let serverGen = 1;

	const client = createChordBrowserClient({
		wsUrl: "ws://127.0.0.1:9999/chord",
		expectedGeneration: 1,
		reconnectDelayMs: 10,
		fetchImpl: async () => ({
			ok: true,
			status: 200,
			json: async () => ({ baseHash: "abc", pluginBundleHash: "def", generation: serverGen }),
		}),
		createSocket: (_url, protocols) => {
			assert.deepEqual(protocols, [CHORD_SUBPROTOCOL]);
			const sock = {
				binaryType: "arraybuffer",
				readyState: 1,
				onopen: null,
				onmessage: null,
				onclose: null,
				send: (bytes) => sentFrames.push(bytes),
				close: () => {
					sock.readyState = 3;
					sock.onclose?.({});
				},
			};
			lastSocket = sock;
			return sock;
		},
	});

	client.connect();
	lastSocket.onopen?.({});
	assert.equal(sentFrames.length, 1);

	const serverHello = encodeFrame({
		message: { kind: "hello", protocol: PROTOCOL_VERSION, incarnation: "01950000-0000-7000-8000-000000000001" },
	});
	lastSocket.onmessage?.({ data: serverHello });
	assert.equal(client.state(), "connected");

	const unsub1 = client.subscribe("fixture:alpha", () => {});
	const unsub2 = client.subscribe("fixture:alpha", () => {});
	assert.equal(client.activeSubscriptionCount(), 2);

	unsub1();
	assert.equal(client.activeSubscriptionCount(), 1);
	unsub2();
	assert.equal(client.activeSubscriptionCount(), 0);

	serverGen = 2;
	const check = await client.checkGeneration();
	assert.equal(check.ok, true);
	assert.equal(client.state(), "outdated");
	assert.equal(client.generation(), 2);

	client.dispose();
	assert.equal(client.activeSubscriptionCount(), 0);
});

test("third-party web bundler keeps host peers external and serves dual-name import map", async () => {
	const {
		HOST_WEB_PEERS,
		WebBundlerError,
		bundleThirdPartyWebFacet,
		createImportMapEntries,
		isExternalHostPeer,
	} = await import("../src/bundler/index.ts");

	for (const peer of HOST_WEB_PEERS) {
		assert.equal(isExternalHostPeer(peer), true, `expected ${peer} to be external`);
	}

	const importMap = createImportMapEntries("/_pi-roam/peers");
	assert.equal(importMap["@earendil-works/pi-roam/v1/web"], importMap["@ultron/roam/v1/web"]);
	assert.equal(importMap.react, "/_pi-roam/peers/react.js");

	const bundled = bundleThirdPartyWebFacet({
		pluginId: "acme.tally",
		entryCode: [
			'import React from "react";',
			'import { SUBPATH } from "@earendil-works/pi-roam/v1/web";',
			'import { formatCount } from "./helper.mjs";',
			"export function view(n) { return [React, SUBPATH, formatCount(n)]; }",
		].join("\n"),
		localModules: {
			"./helper.mjs": 'export function formatCount(n) { return `count=${n}`; }',
		},
	});

	assert.deepEqual(bundled.externalPeers, ["@earendil-works/pi-roam/v1/web", "react"]);
	assert.match(bundled.code, /import React from "react";/);
	assert.match(bundled.code, /import \{ SUBPATH \} from "@earendil-works\/pi-roam\/v1\/web";/);
	assert.match(bundled.code, /function formatCount\(n\)/);
	assert.equal(bundled.contentHash.length, 8);

	assert.throws(
		() =>
			bundleThirdPartyWebFacet({
				pluginId: "acme.bad",
				entryCode: 'import { secret } from "@earendil-works/pi-roam/internal"; export const x = secret;',
			}),
		(err) => err instanceof WebBundlerError && err.code === "unsupported-module",
	);
});

const {
	normalizeChord,
	resolveChordForPlatform,
	formatChordForPlatform,
	chordFromKeyboardEvent,
	isReservedChord,
	isComposingEvent,
	isEditableTarget,
} = await import("../src/keys/chord.ts");
const { parseKeybindingsJson, resolveKeybindings } = await import("../src/keys/layers.ts");
const { CommandRegistry } = await import("../src/keys/registry.ts");
const { PreferencesSyncClient } = await import("../src/keys/sync.ts");

test("PR-30 KeyChord normalization, Mac/Win modifiers, reserved keys, IME and editable guards", () => {
	assert.equal(normalizeChord("Shift + Mod + K"), "mod+shift+k");
	assert.equal(resolveChordForPlatform("mod+k", "mac"), "meta+k");
	assert.equal(resolveChordForPlatform("mod+k", "windows-linux"), "ctrl+k");
	assert.equal(formatChordForPlatform("mod+k", "mac"), "⌘K");
	assert.equal(formatChordForPlatform("mod+k", "windows-linux"), "Ctrl+K");
	assert.equal(isReservedChord("mod+w"), true);
	assert.equal(isReservedChord("ctrl+t"), true);
	assert.equal(isReservedChord("alt+f4"), true);
	assert.equal(isReservedChord("f12"), true);
	assert.equal(isReservedChord("alt+j"), false);

	assert.equal(isComposingEvent({ key: "a", isComposing: true }), true);
	assert.equal(isComposingEvent({ key: "a", keyCode: 229 }), true);
	assert.equal(isComposingEvent({ key: "Process" }), true);
	assert.equal(isComposingEvent({ key: "k", ctrlKey: true }), false);

	assert.equal(isEditableTarget({ tagName: "TEXTAREA" }), true);
	assert.equal(isEditableTarget({ tagName: "INPUT" }), true);
	assert.equal(isEditableTarget({ tagName: "DIV", isContentEditable: true }), true);
	assert.equal(isEditableTarget({ tagName: "DIV", isContentEditable: false }), false);

	assert.equal(chordFromKeyboardEvent({ key: "k", metaKey: true }, "mac"), "mod+k");
	assert.equal(chordFromKeyboardEvent({ key: "k", ctrlKey: true }, "windows-linux"), "mod+k");
});

test("PR-30 CommandRegistry scope priority, single-winner dispatch, layer precedence, and 500+ command search", () => {
	const fired = [];
	const reg = new CommandRegistry();
	reg.registerMany([
		{ id: "cmd.global", title: "Global Action", scope: "global", defaultChords: ["alt+j"], run: () => fired.push("global") },
		{ id: "cmd.pane", title: "Pane Action", scope: "pane", defaultChords: ["alt+j"], run: () => fired.push("pane") },
		{ id: "cmd.modal", title: "Modal Action", scope: "modal", defaultChords: ["alt+j"], run: () => fired.push("modal") },
		{
			id: "cmd.editable",
			title: "Editable Allowed",
			scope: "global",
			defaultChords: ["mod+k"],
			allowInEditable: true,
			run: () => fired.push("editable"),
		},
	]);

	reg.setActiveScopes(["global", "pane"]);
	const res1 = reg.dispatchKeyEvent({ key: "j", altKey: true }, { platform: "windows-linux" });
	assert.equal(res1.fired, true);
	assert.equal(res1.commandId, "cmd.pane");
	assert.deepEqual(fired, ["pane"]);

	reg.pushScope("modal");
	const res2 = reg.dispatchKeyEvent({ key: "j", altKey: true }, { platform: "windows-linux" });
	assert.equal(res2.fired, true);
	assert.equal(res2.commandId, "cmd.modal");
	assert.deepEqual(fired, ["pane", "modal"]);

	const resEditableBlocked = reg.dispatchKeyEvent(
		{ key: "j", altKey: true, target: { tagName: "TEXTAREA" } },
		{ platform: "windows-linux" },
	);
	assert.equal(resEditableBlocked.fired, false);
	assert.equal(resEditableBlocked.reason, "editable-blocked");

	const resComposeBlocked = reg.dispatchKeyEvent(
		{ key: "j", altKey: true, isComposing: true },
		{ platform: "windows-linux" },
	);
	assert.equal(resComposeBlocked.fired, false);
	assert.equal(resComposeBlocked.reason, "composing");

	const parsed = parseKeybindingsJson('// comment\n{"cmd.global":{"add":["alt+x"],"remove":["alt+j"]}}');
	assert.equal(parsed.ok, true);
	const resolved = resolveKeybindings(reg.list(), { "cmd.global": { add: ["alt+y"], remove: ["alt+j"] } }, parsed.map);
	const globalBinding = resolved.bindings.find((b) => b.commandId === "cmd.global");
	assert.deepEqual(globalBinding.chords, ["alt+y", "alt+x"]);

	const bulk = [];
	for (let i = 0; i < 520; i++) {
		bulk.push({ id: `bulk.cmd.${i}`, title: `Bulk Command ${i}`, scope: "global", defaultChords: [], run: () => {} });
	}
	reg.registerMany(bulk);
	const hits = reg.searchCommands("bulk command 499", 20);
	assert.equal(hits[0].command.id, "bulk.cmd.499");
});

test("PR-30 PreferencesSyncClient reconciles 409 optimistic revision conflicts automatically", async () => {
	let attempts = 0;
	const fakeFetch = async (_url, init) => {
		attempts += 1;
		const body = JSON.parse(init.body);
		if (attempts === 1) {
			assert.equal(body.expectedRevision, 0);
			return new Response(JSON.stringify({ error: "revision_conflict", current: 2 }), {
				status: 409,
				headers: { "content-type": "application/json" },
			});
		}
		assert.equal(body.expectedRevision, 2);
		return new Response(JSON.stringify({ personalRevision: 3, personal: body.changes }), {
			status: 200,
			headers: { "content-type": "application/json" },
		});
	};
	const client = new PreferencesSyncClient({ token: "test-tok", fetchImpl: fakeFetch });
	const res = await client.savePersonalBindings({ "pi.commands.quick-action": { add: ["alt+j"], remove: ["alt+p"] } }, 0);
	assert.equal(res.ok, true);
	assert.equal(res.data.personalRevision, 3);
	assert.equal(attempts, 2);
	client.dispose();
});

test("GenerationController reloads affected third-party web bundles without changing server PID and detects stale tabs", async () => {
	assert.equal(
		buildPluginBundleUrl("/_pi-roam", "acme.live", 2),
		"/_pi-roam/plugins/acme.live/web.js?gen=2",
	);

	const fetched = [];
	const ctrl = createGenerationController({
		initialGenerationNum: 1,
		initialServerPid: 4242,
		loadBundle: async (pluginId, genNum, url) => {
			fetched.push({ pluginId, genNum, url });
			return `// bundle ${pluginId} gen=${genNum}`;
		},
	});

	const noop = await ctrl.applyEvent({
		generationNum: 1,
		generationId: "gen_1",
		serverPid: 4242,
		kind: "live_reload",
		affectedPlugins: ["acme.live"],
		restartNeeded: [],
		publishedAtMs: 1000,
	});
	assert.equal(noop.action, "no_op");
	assert.equal(fetched.length, 0);

	const reloaded = await ctrl.applyEvent({
		generationNum: 2,
		generationId: "gen_2",
		serverPid: 4242,
		kind: "live_reload",
		affectedPlugins: ["acme.live"],
		restartNeeded: [],
		publishedAtMs: 2000,
	});
	assert.equal(reloaded.action, "reloaded");
	assert.equal(reloaded.serverPid, 4242);
	assert.deepEqual(reloaded.reloadedPlugins, ["acme.live"]);
	assert.equal(ctrl.state().generationId, "gen_2");
	assert.equal(ctrl.state().bundles["acme.live"].source, "// bundle acme.live gen=2");
	assert.equal(ctrl.isTabStale(), false);

	const old = await ctrl.applyEvent({
		generationNum: 1,
		generationId: "gen_1",
		serverPid: 4242,
		kind: "live_reload",
		affectedPlugins: ["acme.live"],
		restartNeeded: [],
		publishedAtMs: 2100,
	});
	assert.equal(old.action, "ignored_out_of_order");
	assert.equal(ctrl.state().generationNum, 2);

	const restart = await ctrl.applyEvent({
		generationNum: 2,
		generationId: "gen_2",
		serverPid: 4242,
		kind: "restart_required",
		affectedPlugins: [],
		restartNeeded: ["crates/roam-plugins/src/builtin/control/plugin.rs"],
		publishedAtMs: 3000,
	});
	assert.equal(restart.action, "restart_required");
	assert.deepEqual(ctrl.state().restartNeeded, ["crates/roam-plugins/src/builtin/control/plugin.rs"]);
	assert.equal(ctrl.state().generationNum, 2);

	const skipped = await ctrl.applyEvent({
		generationNum: 5,
		generationId: "gen_5",
		serverPid: 4242,
		kind: "live_reload",
		affectedPlugins: ["acme.live"],
		restartNeeded: [],
		publishedAtMs: 4000,
	});
	assert.equal(skipped.action, "stale_tab");
	assert.equal(ctrl.isTabStale(), true);

	ctrl.markReloadedAfterRestart(9001, 1);
	assert.equal(ctrl.isTabStale(), false);
	assert.equal(ctrl.state().serverPid, 9001);
	assert.equal(ctrl.state().generationNum, 1);
	assert.deepEqual(ctrl.state().restartNeeded, []);

	const pidChanged = await ctrl.applyEvent({
		generationNum: 2,
		generationId: "gen_2",
		serverPid: 9999,
		kind: "live_reload",
		affectedPlugins: ["acme.live"],
		restartNeeded: [],
		publishedAtMs: 5000,
	});
	assert.equal(pidChanged.action, "stale_tab");
	assert.equal(ctrl.isTabStale(), true);
});

test("composer-slots tokens preserve same-named distinct ids, unicode, spaces, and reject stale completions", async () => {
	const {
		StaleCompletionGuard,
		decodeMentionToken,
		detectMentionTrigger,
		encodeMentionToken,
		extractMentionTokens,
		insertTokenAtTrigger,
		sanitizeDisplayLabel,
	} = await import("../src/composer-slots/tokens.ts");

	const adaEng = encodeMentionToken({
		kind: "person",
		targetId: "person-ada-eng",
		displayLabel: "Ada Lovelace",
	});
	const adaOps = encodeMentionToken({
		kind: "person",
		targetId: "person-ada-ops",
		displayLabel: "Ada Lovelace",
	});
	assert.notEqual(adaEng, adaOps);
	assert.equal(decodeMentionToken(adaEng)?.targetId, "person-ada-eng");
	assert.equal(decodeMentionToken(adaOps)?.targetId, "person-ada-ops");

	const unicodeTok = encodeMentionToken({
		kind: "path",
		targetId: "docs/計画 🚀 file.md",
		displayLabel: "計画 🚀\u202E\n<script>x</script>",
	});
	const parsedUni = decodeMentionToken(unicodeTok);
	assert.equal(parsedUni?.targetId, "docs/計画 🚀 file.md");
	assert.equal(parsedUni?.displayLabel.includes("\u202E"), false);
	assert.equal(parsedUni?.displayLabel.includes("\n"), false);
	assert.equal(sanitizeDisplayLabel("   \n\t  "), "unnamed");

	const trigger = detectMentionTrigger("Hello @Ada", 10);
	assert.deepEqual(trigger, { start: 6, end: 10, query: "Ada" });
	const inserted = insertTokenAtTrigger("Hello @Ada", trigger, adaOps);
	const extracted = extractMentionTokens(`${inserted.nextText}and ${adaEng}`);
	assert.equal(extracted.mentions.length, 2);
	assert.equal(extracted.mentions[0]?.targetId, "person-ada-ops");
	assert.equal(extracted.mentions[1]?.targetId, "person-ada-eng");

	const guard = new StaleCompletionGuard();
	const s1 = guard.nextSeq();
	const s2 = guard.nextSeq();
	const s3 = guard.nextSeq();
	assert.equal(guard.accept(s2), true);
	assert.equal(guard.accept(s1), false, "stale seq 1 must be rejected after seq 2");
	assert.equal(guard.appliedSeq, s2);
	assert.equal(guard.accept(s3), true);
	assert.equal(guard.appliedSeq, s3);
});

const {
	ATOMIC_ACTIVATION_UNIT,
	APP_TILES,
	resolveFacetAvailability,
	canToggleOffer,
	matchFrameRoute,
} = await import("../src/frame/model.ts");
const {
	createFocusRestorer,
	validateSiblingName,
	checkProtectedControl,
	wouldCreateMoveCycle,
	reorderIds,
	canConfirmArchive,
	computeSettingsWindow,
} = await import("../src/dialogs/model.ts");
const {
	allowedActionsForRole,
	sanitizeShareView,
	reconcileBackNavigation,
	canCommitDialog,
	copyInviteLink,
} = await import("../src/share/model.ts");

test("PR-38 frame: atomic unit, opt-in offers, unavailable facet fallback, and deep links", () => {
	assert.deepEqual(ATOMIC_ACTIVATION_UNIT, ["pi.chrome", "pi.things"]);
	assert.ok(APP_TILES.some((t) => t.href === "/settings"));
	assert.ok(APP_TILES.some((t) => t.href === "/plugins"));
	assert.ok(APP_TILES.some((t) => t.href === "/me"));

	const offers = [
		{ id: "pi.chrome", title: "Chrome", description: "", optIn: false, enabled: true, available: true, activationUnit: "pi.chrome+pi.things" },
		{ id: "pi.canvas", title: "Canvas", description: "", optIn: true, enabled: false, available: true, activationUnit: null },
		{ id: "pi.missing", title: "Missing", description: "", optIn: true, enabled: false, available: false, activationUnit: null },
	];
	assert.equal(canToggleOffer(offers[0], false).ok, false);
	assert.equal(canToggleOffer(offers[1], true).ok, true);
	assert.equal(canToggleOffer(offers[2], true).ok, false);

	assert.equal(resolveFacetAvailability(offers, "pi.chrome").status, "ready");
	assert.equal(resolveFacetAvailability(offers, "pi.canvas").status, "opt-in-disabled");
	assert.equal(resolveFacetAvailability(offers, "pi.missing").status, "unavailable");
	assert.equal(resolveFacetAvailability(offers, "pi.unknown").status, "unavailable");

	assert.deepEqual(matchFrameRoute("/settings"), { kind: "things-admin" });
	assert.deepEqual(matchFrameRoute("/plugins"), { kind: "plugins" });
	assert.deepEqual(matchFrameRoute("/me"), { kind: "me" });
	assert.deepEqual(matchFrameRoute("/share/child-roadmap"), { kind: "share", objectId: "child-roadmap" });
	assert.deepEqual(matchFrameRoute("/object/child-roadmap"), { kind: "object", objectId: "child-roadmap" });
	assert.deepEqual(matchFrameRoute("/facet/pi.missing"), { kind: "facet", pluginId: "pi.missing" });
	assert.equal(isKnownRoute(parseRouteScope("/settings", 1)), true);
	assert.equal(isKnownRoute(parseRouteScope("/share/child-roadmap", 1)), true);
	assert.equal(isKnownRoute(parseRouteScope("/plugins", 1)), true);
	assert.equal(isKnownRoute(parseRouteScope("/me", 1)), true);
});

test("PR-38 dialogs: duplicate name, locked elevation expiry, cycle check, reorder, archive confirm, focus restore, and 1000-object window", () => {
	const objs = [
		{ id: "root", name: "Main Workspace", kind: "workspace", parentId: null, orderIndex: 0, ownerId: "o", isPrivate: false, archived: false, effectiveRole: "admin", visibleActions: ["read", "edit", "archive"] },
		{ id: "c1", name: "Q4 Roadmap", kind: "document", parentId: "root", orderIndex: 0, ownerId: "o", isPrivate: false, archived: false, effectiveRole: "admin", visibleActions: ["read", "edit", "archive"] },
		{ id: "c2", name: "Specs", kind: "folder", parentId: "root", orderIndex: 1, ownerId: "o", isPrivate: false, archived: false, effectiveRole: "admin", visibleActions: ["read", "edit", "archive"] },
	];

	assert.equal(validateSiblingName(objs, "root", "q4 roadmap").ok, false);
	assert.equal(validateSiblingName(objs, "root", "Q4 Roadmap", "c1").ok, true);
	assert.equal(validateSiblingName(objs, "root", "New Folder").ok, true);

	assert.equal(wouldCreateMoveCycle(objs, "root", "c1"), true);
	assert.equal(wouldCreateMoveCycle(objs, "c1", "c2"), false);
	assert.deepEqual(reorderIds(["c1", "c2", "c3"], 2, 0), ["c3", "c1", "c2"]);

	const activeElev = { active: true, expiresAtMs: 5000, remainingMs: 2000 };
	assert.equal(checkProtectedControl(activeElev, 4000).allowed, true);
	assert.equal(checkProtectedControl(activeElev, 5000).allowed, false);

	assert.equal(canConfirmArchive("wrong", "Q4 Roadmap", true, activeElev, 4000).ok, false);
	assert.equal(canConfirmArchive("Q4 Roadmap", "Q4 Roadmap", false, activeElev, 4000).ok, false);
	assert.equal(canConfirmArchive("Q4 Roadmap", "Q4 Roadmap", true, activeElev, 6000).ok, false);
	assert.equal(canConfirmArchive("Q4 Roadmap", "Q4 Roadmap", true, activeElev, 4000).ok, true);

	let focused = "";
	const restorer = createFocusRestorer();
	restorer.capture({ focus: () => { focused = "trigger-btn"; } });
	restorer.capture({ focus: () => { focused = "nested-btn"; } });
	assert.equal(restorer.restore(), true);
	assert.equal(focused, "nested-btn");
	assert.equal(restorer.restore(), true);
	assert.equal(focused, "trigger-btn");
	assert.equal(restorer.restore(), false);

	const thousand = Array.from({ length: 1000 }, (_, i) => i);
	const win = computeSettingsWindow(thousand, 980, 40);
	assert.equal(win.totalCount, 1000);
	assert.equal(win.startIndex, 960);
	assert.equal(win.endIndex, 1000);
	assert.equal(win.items.length, 40);
});

test("PR-38 share: forbidden action stripping, back-navigation revoke clearing, stale dialog commit, and invite copy", async () => {
	assert.deepEqual(allowedActionsForRole("none"), []);
	assert.deepEqual(allowedActionsForRole("viewer"), ["read"]);

	const granted = sanitizeShareView({
		object: { id: "c1", name: "Roadmap", kind: "document", parentId: "root", orderIndex: 0, ownerId: "o", isPrivate: false, archived: false, effectiveRole: "viewer", visibleActions: ["read", "archive", "share"] },
		privateNote: "SECRET-NOTE",
		effectiveRole: "viewer",
		visibleActions: ["read", "archive", "share"],
		effectiveSettings: [],
		grants: [{ objectId: "c1", target: { kind: "person", id: "p1" }, role: "viewer", grantedBy: "o", updatedAtMs: 1 }],
		groups: [],
		members: [],
		requests: [],
		invites: [{ inviteId: "i1", objectId: "c1", role: "viewer", url: "http://x", expiresAtMs: 9999, createdBy: "o" }],
		accessVersion: 2,
		revision: 2,
		elevation: { active: false, expiresAtMs: null, remainingMs: 0 },
	});
	assert.equal(granted.access, "granted");
	assert.deepEqual(granted.visibleActions, ["read"]);
	assert.deepEqual(granted.state.grants, []);
	assert.deepEqual(granted.state.invites, []);

	const afterBack = reconcileBackNavigation(granted, null, "Access revoked");
	assert.equal(afterBack.access, "denied");
	assert.equal(afterBack.privateNote, null);
	assert.deepEqual(afterBack.visibleActions, []);

	assert.equal(canCommitDialog(2, 2), true);
	assert.equal(canCommitDialog(2, 3), false);

	let copiedText = "";
	const okCopy = await copyInviteLink("http://127.0.0.1/_pi-roam/redeem#token=abc", {
		writeText: async (txt) => { copiedText = txt; },
	});
	assert.equal(okCopy.copied, true);
	assert.equal(copiedText, "http://127.0.0.1/_pi-roam/redeem#token=abc");

	const fallbackCopy = await copyInviteLink("http://127.0.0.1/_pi-roam/redeem#token=xyz", null);
	assert.equal(fallbackCopy.copied, false);
	assert.equal(fallbackCopy.fallbackText, "http://127.0.0.1/_pi-roam/redeem#token=xyz");
});

const {
	filterProviderModels,
	windowProviderModels,
	formatModelCost,
	listCapabilityBadges,
} = await import("../src/providers/model.ts");

test("PR-29 provider model picker filtering, windowing, cost formatting, and capability badges", () => {
	const models = Array.from({ length: 1000 }, (_, i) => ({
		id: `bench-model-${String(i).padStart(4, "0")}`,
		providerKind: i % 2 === 0 ? "anthropic-messages" : "openai-compatible",
		displayName: `Model #${i}`,
		contextWindow: 128000,
		maxOutputTokens: 8192,
		cost: {
			inputPerMillionUsd: i === 0 ? 0 : 3,
			outputPerMillionUsd: i === 0 ? 0 : 15,
			cacheReadPerMillionUsd: 0.3,
			cacheWritePerMillionUsd: 3.75,
			currency: "USD",
		},
		capabilities: {
			streaming: true,
			toolUse: i % 3 !== 0,
			vision: i % 2 === 0,
			reasoning: i % 4 === 0,
			thinkingLevels: i % 4 === 0 ? ["low", "high"] : [],
		},
		source: "custom",
	}));

	const filtered = filterProviderModels(models, "0042", "anthropic-messages");
	assert.equal(filtered.length, 1);
	assert.equal(filtered[0].id, "bench-model-0042");

	const win = windowProviderModels(models, 0, 30);
	assert.equal(win.total, 1000);
	assert.equal(win.items.length, 30);

	assert.equal(formatModelCost(models[0].cost), "Local / $0");
	assert.equal(formatModelCost(models[1].cost), "$3.00 in / $15.00 out per 1M");
	assert.deepEqual(listCapabilityBadges(models[0].capabilities), ["streaming", "vision", "reasoning"]);
});
