import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const DIST_DIR = path.join(WEB_ROOT, "dist");
const CHROMIUM_EXEC = process.env.CHROMIUM_EXEC || "/usr/bin/chromium";

function resolvePlaywrightEntry() {
	if (process.env.PLAYWRIGHT_ENTRY && existsSync(process.env.PLAYWRIGHT_ENTRY)) {
		return process.env.PLAYWRIGHT_ENTRY;
	}
	const miseBase = path.join(os.homedir(), ".local/share/mise/installs/npm-playwright");
	if (existsSync(miseBase)) {
		for (const ver of readdirSync(miseBase).sort().reverse()) {
			const candidate = path.join(miseBase, ver, "lib/node_modules/playwright/index.mjs");
			if (existsSync(candidate)) return candidate;
		}
	}
	throw new Error("Playwright entrypoint not found; set PLAYWRIGHT_ENTRY");
}

const { chromium } = await import(pathToFileURL(resolvePlaywrightEntry()).href);

function pickFreePort() {
	return new Promise((resolve, reject) => {
		const srv = net.createServer();
		srv.unref();
		srv.on("error", reject);
		srv.listen(0, "127.0.0.1", () => {
			const addr = srv.address();
			const port = typeof addr === "object" && addr ? addr.port : 0;
			srv.close(() => resolve(port));
		});
	});
}

function contentTypeFor(filePath) {
	if (filePath.endsWith(".html")) return "text/html; charset=utf-8";
	if (filePath.endsWith(".js") || filePath.endsWith(".mjs")) return "application/javascript; charset=utf-8";
	if (filePath.endsWith(".css")) return "text/css; charset=utf-8";
	if (filePath.endsWith(".json")) return "application/json; charset=utf-8";
	if (filePath.endsWith(".svg")) return "image/svg+xml";
	return "application/octet-stream";
}

function buildHarnessHtml(hostKind, sessionId) {
	return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Host Harness (${hostKind})</title></head>
<body>
<iframe id="roam-frame" src="/host-bridge" style="width:100%;height:700px;border:0"></iframe>
<iframe id="evil-sibling" src="/harness/evil" style="width:10px;height:10px;border:0"></iframe>
<script>
const CHANNEL = "pi.host-bridge.v1";
const VERSION = 1;
const HOST_KIND = ${JSON.stringify(hostKind)};
const SESSION_ID = ${JSON.stringify(sessionId)};
window.__HOST_LOG__ = [];
window.__HOST_READY__ = false;

window.addEventListener("message", (event) => {
	const frame = document.getElementById("roam-frame");
	if (!frame || event.source !== frame.contentWindow) return;
	const msg = event.data;
	if (!msg || msg.channel !== CHANNEL) return;
	window.__HOST_LOG__.push(msg);
	if (msg.type === "page:ready") {
		window.__HOST_READY__ = true;
	}
	if (msg.type === "page:rpcRequest") {
		const res = msg.method === "navigation.handoff"
			? { handled: true, resolvedHref: msg.params?.href || "/sessions" }
			: { pong: msg.params?.i ?? true };
		frame.contentWindow.postMessage({
			channel: CHANNEL,
			version: VERSION,
			type: "host:rpcResponse",
			sessionId: SESSION_ID,
			rpcId: msg.rpcId,
			ok: true,
			result: res,
		}, window.location.origin);
	}
});

window.__SEND_HOST__ = (payload) => {
	const frame = document.getElementById("roam-frame");
	frame.contentWindow.postMessage({
		channel: CHANNEL,
		version: VERSION,
		sessionId: SESSION_ID,
		...payload,
	}, window.location.origin);
};
</script>
</body>
</html>`;
}

const EVIL_SIBLING_HTML = `<!doctype html>
<html><body>
<script>
window.__ATTACK_ROAM__ = (sessionId) => {
	const target = window.parent.document.getElementById("roam-frame").contentWindow;
	target.postMessage({
		channel: "pi.host-bridge.v1",
		version: 1,
		type: "host:signIn",
		sessionId,
		accountId: "attacker@evil.test",
	}, window.location.origin);
	target.postMessage({
		channel: "pi.host-bridge.v1",
		version: 1,
		type: "host:phoneRail",
		sessionId,
		override: { hidden: true },
	}, window.location.origin);
};
</script>
</body></html>`;

function startStaticServer(port) {
	const indexHtml = readFileSync(path.join(DIST_DIR, "index.html"), "utf8");
	return new Promise((resolve, reject) => {
		const server = http.createServer((req, res) => {
			const url = new URL(req.url || "/", `http://127.0.0.1:${port}`);
			if (url.pathname === "/harness/desktop") {
				res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
				res.end(buildHarnessHtml("desktop-mac", "sess-desktop-e2e"));
				return;
			}
			if (url.pathname === "/harness/radius") {
				res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
				res.end(buildHarnessHtml("radius-webview", "sess-radius-e2e"));
				return;
			}
			if (url.pathname === "/harness/evil") {
				res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
				res.end(EVIL_SIBLING_HTML);
				return;
			}
			if (url.pathname === "/_ultron-roam/base-meta") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ baseHash: "e2e", pluginBundleHash: "e2e", generation: 1 }));
				return;
			}
			const candidate = path.join(DIST_DIR, url.pathname.replace(/^\/+/, ""));
			if (candidate.startsWith(DIST_DIR) && existsSync(candidate) && statSync(candidate).isFile()) {
				const body = readFileSync(candidate);
				res.writeHead(200, { "Content-Type": contentTypeFor(candidate) });
				res.end(body);
				return;
			}
			res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
			res.end(indexHtml);
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

function percentile(sorted, p) {
	const idx = Math.min(sorted.length - 1, Math.floor((p / 100) * sorted.length));
	return sorted[idx];
}

assert.ok(existsSync(path.join(DIST_DIR, "index.html")), "apps/roam-web/dist must be built before running live test");

const port = await pickFreePort();
const baseUrl = `http://127.0.0.1:${port}`;
const server = await startStaticServer(port);
const browser = await chromium.launch({
	executablePath: CHROMIUM_EXEC,
	headless: true,
	args: ["--no-sandbox", "--disable-gpu"],
});

try {
	const pageErrors = [];

	const desktopCtx = await browser.newContext();
	const desktopPage = await desktopCtx.newPage();
	desktopPage.on("pageerror", (err) => pageErrors.push(`desktop: ${err.message}`));
	await desktopPage.goto(`${baseUrl}/harness/desktop`, { waitUntil: "domcontentloaded" });

	const roamFrame = desktopPage.frameLocator("#roam-frame");
	await roamFrame.getByTestId("host-bridge-view").waitFor({ state: "visible", timeout: 15000 });

	await desktopPage.evaluate(() => {
		window.__SEND_HOST__({
			type: "host:hello",
			hostKind: "desktop-mac",
			capabilities: ["hostSignIn", "navigationHandoff", "phoneRailOverride", "externalOpen", "clipboard"],
			seq: 1,
		});
	});

	await desktopPage.waitForFunction(() => window.__HOST_READY__ === true, { timeout: 10000 });
	assert.equal(await roamFrame.getByTestId("host-bridge-mode").textContent(), "connected");
	assert.equal(await roamFrame.getByTestId("host-bridge-kind").textContent(), "desktop-mac");
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-custody").textContent(), "Custody: host");
	assert.equal(await roamFrame.getByTestId("host-bridge-page-signout-btn").count(), 0);

	await desktopPage.evaluate(() => {
		window.__SEND_HOST__({ type: "host:signIn", accountId: "mac-alice@roam.test" });
	});
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-status").textContent(), "Status: authenticated");
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-account").textContent(), "Account: mac-alice@roam.test");

	const evilFrame = desktopPage.frames().find((f) => f.url().endsWith("/harness/evil"));
	assert.ok(evilFrame, "evil sibling iframe must be mounted");
	await evilFrame.evaluate(() => window.__ATTACK_ROAM__("sess-desktop-e2e"));

	await desktopPage.waitForTimeout(50);
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-account").textContent(), "Account: mac-alice@roam.test");
	assert.equal(await roamFrame.getByTestId("host-bridge-spoofed-count").textContent(), "Rejected spoofed: 2");

	await desktopPage.evaluate(() => {
		window.__SEND_HOST__({
			type: "host:phoneRail",
			override: {
				hidden: false,
				reserveLeadingPx: 48,
				reserveTrailingPx: 12,
				safeAreaBottomPx: 20,
				customItems: [{ id: "sessions", label: "Sessions", href: "/sessions" }],
			},
		});
	});
	assert.equal(await roamFrame.getByTestId("phone-rail").getAttribute("data-host-override"), "true");

	await roamFrame.getByTestId("host-bridge-handoff-btn").click();
	await roamFrame.getByTestId("host-bridge-handoff-result").waitFor({ state: "visible", timeout: 5000 });
	assert.equal(
		await roamFrame.getByTestId("host-bridge-handoff-result").textContent(),
		"handled=true fallback=none href=/sessions",
	);

	const childFrame = desktopPage.frames().find((f) => f.url().includes("/host-bridge"));
	assert.ok(childFrame, "roam child frame must be resolved");
	const latencies = await childFrame.evaluate(async () => {
		const samples = [];
		const bridge = window.__ROAM_HOST_BRIDGE__;
		for (let i = 0; i < 1000; i++) {
			const t0 = performance.now();
			const res = await bridge.requestRpc("ping", { i });
			const dt = performance.now() - t0;
			if (res.pong !== i) throw new Error(`rpc mismatch at ${i}`);
			samples.push(dt);
		}
		return samples;
	});
	latencies.sort((a, b) => a - b);
	const p50 = percentile(latencies, 50);
	const p95 = percentile(latencies, 95);
	console.log(`1000 host-bridge RPC round trips: p50=${p50.toFixed(3)}ms p95=${p95.toFixed(3)}ms`);
	assert.ok(p95 <= 20.0, `p95 RPC latency ${p95.toFixed(3)}ms exceeded 20.0ms cap`);

	await childFrame.evaluate(() => window.__ROAM_SET_TOKEN__?.("ephemeral-host-token"));
	await desktopPage.evaluate(() => {
		window.__SEND_HOST__({ type: "host:revoke", reason: "mac-keychain-locked" });
	});
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-status").textContent(), "Status: signed-out");
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-account").textContent(), "Account: none");
	assert.equal(await roamFrame.getByTestId("host-bridge-signin-revoked").textContent(), "Revoked: mac-keychain-locked");
	const clearedToken = await childFrame.evaluate(() => window.localStorage.getItem("roam.bearerToken"));
	assert.equal(clearedToken, null, "bearer token must be cleared on host revocation");
	await desktopCtx.close();

	const radiusCtx = await browser.newContext();
	const radiusPage = await radiusCtx.newPage();
	radiusPage.on("pageerror", (err) => pageErrors.push(`radius: ${err.message}`));
	await radiusPage.goto(`${baseUrl}/harness/radius`, { waitUntil: "domcontentloaded" });
	const radiusFrame = radiusPage.frameLocator("#roam-frame");
	await radiusFrame.getByTestId("host-bridge-view").waitFor({ state: "visible", timeout: 15000 });
	await radiusPage.evaluate(() => {
		window.__SEND_HOST__({
			type: "host:hello",
			hostKind: "radius-webview",
			capabilities: ["hostSignIn", "navigationHandoff", "phoneRailOverride"],
			seq: 1,
		});
		window.__SEND_HOST__({ type: "host:signIn", accountId: "radius-bob@roam.test" });
	});
	assert.equal(await radiusFrame.getByTestId("host-bridge-kind").textContent(), "radius-webview");
	assert.equal(await radiusFrame.getByTestId("host-bridge-signin-account").textContent(), "Account: radius-bob@roam.test");
	await radiusPage.evaluate(() => {
		window.__SEND_HOST__({ type: "host:disconnect", reason: "radius-closed" });
	});
	assert.equal(await radiusFrame.getByTestId("host-bridge-mode").textContent(), "disconnected");
	assert.equal(await radiusFrame.getByTestId("host-bridge-signin-status").textContent(), "Status: signed-out");
	assert.equal(await radiusFrame.getByTestId("phone-rail").getAttribute("data-host-override"), "false");
	await radiusCtx.close();

	const standaloneCtx = await browser.newContext();
	const standalonePage = await standaloneCtx.newPage();
	standalonePage.on("pageerror", (err) => pageErrors.push(`standalone: ${err.message}`));
	await standalonePage.goto(`${baseUrl}/host-bridge`, { waitUntil: "domcontentloaded" });
	await standalonePage.getByTestId("host-bridge-view").waitFor({ state: "visible", timeout: 15000 });
	assert.equal(await standalonePage.getByTestId("host-bridge-mode").textContent(), "standalone");
	assert.equal(await standalonePage.getByTestId("host-bridge-kind").textContent(), "standalone");
	await standalonePage.getByTestId("host-bridge-standalone-banner").waitFor({ state: "visible" });
	await standalonePage.getByTestId("host-bridge-page-signout-btn").waitFor({ state: "visible" });
	assert.equal(await standalonePage.getByTestId("phone-rail").getAttribute("data-host-override"), "false");
	await standalonePage.getByTestId("host-bridge-handoff-btn").click();
	await standalonePage.waitForURL("**/sessions", { timeout: 5000 });
	await standaloneCtx.close();

	assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join("; ")}`);
	console.log("live-host-bridge E2E passed (desktop-mac, radius-webview, spoofed sibling, 1000-RPC perf, standalone)");
} finally {
	await browser.close();
	await new Promise((resolve) => { server.close(() => resolve()); });
}
