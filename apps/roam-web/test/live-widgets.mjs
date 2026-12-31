import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const REPO_ROOT = path.resolve(WEB_ROOT, "../..");
const DIST_DIR = path.join(WEB_ROOT, "dist");
const SERVER_BIN = path.join(REPO_ROOT, "target/debug/ultron-roam");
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

async function waitForHealth(baseUrl, maxAttempts = 150) {
	let lastErr = "no response";
	for (let attempt = 0; attempt < maxAttempts; attempt++) {
		try {
			const res = await fetch(`${baseUrl}/_ultron-roam/health`);
			if (res.ok) return await res.json();
			lastErr = `HTTP ${res.status}`;
		} catch (err) {
			lastErr = err instanceof Error ? err.message : String(err);
		}
		await delay(100);
	}
	throw new Error(`roam server did not become healthy at ${baseUrl}: ${lastErr}`);
}

function httpRequestWithHost(targetPort, method, reqPath, hostHeader, extraHeaders = {}, bodyText = "") {
	return new Promise((resolve, reject) => {
		const req = http.request(
			{
				hostname: "127.0.0.1",
				port: targetPort,
				path: reqPath,
				method,
				headers: { host: hostHeader, ...(bodyText ? { "Content-Length": Buffer.byteLength(bodyText) } : {}), ...extraHeaders },
			},
			(res) => {
				const chunks = [];
				res.on("data", (c) => chunks.push(c));
				res.on("end", () =>
					resolve({
						status: res.statusCode || 0,
						headers: res.headers,
						body: Buffer.concat(chunks).toString("utf8"),
					}),
				);
			},
		);
		req.on("error", reject);
		if (bodyText) req.write(bodyText);
		req.end();
	});
}

const INTERACTIVE_WIDGET_HTML = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Interactive Widget</title></head>
<body>
<div id="origin"></div>
<div id="parent-blocked"></div>
<div id="state-out"></div>
<div id="presence-out"></div>
<div id="send-out"></div>
<div id="dl-out"></div>
<div id="err-out"></div>
<button id="btn-inc" type="button">Inc</button>
<button id="btn-pres" type="button">Pres</button>
<button id="btn-send-ok" type="button">SendOk</button>
<button id="btn-send-big" type="button">SendBig</button>
<button id="btn-dl" type="button">Download</button>
<button id="btn-err" type="button">TriggerErr</button>
<script>
document.getElementById("origin").textContent = String(window.origin);
try {
  void window.parent.document.title;
  document.getElementById("parent-blocked").textContent = "LEAKED";
} catch {
  document.getElementById("parent-blocked").textContent = "BLOCKED";
}
window.pi.state.watch((val, rev) => {
  document.getElementById("state-out").textContent = JSON.stringify({ val, rev });
});
window.pi.presence.watch((people) => {
  document.getElementById("presence-out").textContent = JSON.stringify(people);
});
document.getElementById("btn-inc").addEventListener("click", () => {
  window.pi.state.change((draft) => {
    draft.count = (typeof draft.count === "number" ? draft.count : 0) + 1;
  });
});
document.getElementById("btn-pres").addEventListener("click", () => {
  window.pi.presence.set({ cursor: 42 });
});
document.getElementById("btn-send-ok").addEventListener("click", async () => {
  await window.pi.send({ ok: true, from: "widget" });
  document.getElementById("send-out").textContent = "SENT_OK";
});
document.getElementById("btn-send-big").addEventListener("click", async () => {
  try {
    await window.pi.send({ pad: "x".repeat(70000) });
    document.getElementById("send-out").textContent = "UNEXPECTED_OK";
  } catch (err) {
    document.getElementById("send-out").textContent = "REFUSED:" + String(err.message || err);
  }
});
document.getElementById("btn-dl").addEventListener("click", async () => {
  const saved = await window.pi.download(new Blob(["hello widget bytes"], { type: "text/plain" }), "../report.txt");
  document.getElementById("dl-out").textContent = saved ? "SAVED" : "CANCELLED";
});
document.getElementById("btn-err").addEventListener("click", async () => {
  console.error("Widget failed at " + location.href + " with secret");
  try {
    await fetch("http://127.0.0.1:1/blocked-by-csp");
  } catch (err) {
    document.getElementById("err-out").textContent = String(err);
  }
});
</script>
</body>
</html>`;

function build100KiBWidgetHtml() {
	const padding = "<!-- " + "P".repeat(102400) + " -->";
	return `<!doctype html>
<html><head><meta charset="utf-8"><title>100KiB Bench</title></head>
<body>${padding}<div id="hydrated">pending</div>
<script>
window.pi.state.get().then((val) => {
  document.getElementById("hydrated").textContent = "hydrated:" + JSON.stringify(val);
});
</script></body></html>`;
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-widgets-e2e-"));
const port = await pickFreePort();
const publicHost = `widgets-proxy.local:${port}`;
const baseUrl = `http://127.0.0.1:${port}`;
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

const serverProc = spawn(
	SERVER_BIN,
	["server", "--host", "127.0.0.1", "--port", String(port), "--public-host", publicHost, "--no-open"],
	{ env: serverEnv, stdio: ["ignore", "pipe", "pipe"] },
);

let stderrLog = "";
serverProc.stderr.on("data", (chunk) => {
	stderrLog += chunk.toString();
});



try {
	await waitForHealth(baseUrl);

	const createRes = await fetch(`${baseUrl}/_ultron-roam/widgets/create`, {
		method: "POST",
		headers: { "Content-Type": "application/json", "x-roam-principal": "alice" },
		body: JSON.stringify({ widgetId: "e2e-widget", title: "E2E Widget", html: INTERACTIVE_WIDGET_HTML }),
	});
	assert.equal(createRes.status, 200);
	const grantBob = await fetch(`${baseUrl}/_ultron-roam/widgets/access`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ widgetId: "e2e-widget", principal: "bob", allow: true }),
	});
	assert.equal(grantBob.status, 200);

	for (const hostHeader of [`127.0.0.1:${port}`, publicHost]) {
		const tokRes = await httpRequestWithHost(
			port,
			"POST",
			"/_ultron-roam/widgets/load-token",
			hostHeader,
			{ "Content-Type": "application/json", "x-roam-principal": "alice" },
			JSON.stringify({ widgetId: "e2e-widget", version: 1 }),
		);
		assert.equal(tokRes.status, 200, `token issue failed on ${hostHeader}: ${tokRes.body}`);
		const tokJson = JSON.parse(tokRes.body);
		const docRes = await httpRequestWithHost(port, "GET", tokJson.loadUrl, hostHeader);
		assert.equal(docRes.status, 200);
		const csp = String(docRes.headers["content-security-policy"] || "");
		assert.ok(csp.includes("sandbox allow-scripts allow-modals"), `missing CSP sandbox on ${hostHeader}`);
		assert.ok(csp.includes("frame-ancestors 'self'"), `missing frame-ancestors on ${hostHeader}`);
		assert.ok(!csp.includes("allow-same-origin"), "must not include allow-same-origin");
		assert.equal(docRes.headers["x-frame-options"], "SAMEORIGIN");
		assert.equal(docRes.headers["cache-control"], "no-store");
		assert.equal(docRes.headers["x-content-type-options"], "nosniff");
		const replayRes = await httpRequestWithHost(port, "GET", tokJson.loadUrl, hostHeader);
		assert.equal(replayRes.status, 403, "one-time token replay must return 403");
	}

	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});

	try {
		const ctxA = await browser.newContext({ acceptDownloads: true, viewport: { width: 1280, height: 800 } });
		const ctxB = await browser.newContext({ acceptDownloads: true, viewport: { width: 1280, height: 800 } });
		const pageA = await ctxA.newPage();
		const pageB = await ctxB.newPage();

		await pageA.goto(`${baseUrl}/widgets?id=e2e-widget&version=1&principal=alice&name=Alice`, {
			waitUntil: "domcontentloaded",
		});
		await pageB.goto(`${baseUrl}/widgets?id=e2e-widget&version=1&principal=bob&name=Bob`, {
			waitUntil: "domcontentloaded",
		});

		await pageA.waitForSelector('[data-testid="widget-frame-shell"][data-widget-status="ready"]');
		await pageB.waitForSelector('[data-testid="widget-frame-shell"][data-widget-status="ready"]');

		const sandboxAttr = await pageA.getAttribute('[data-testid="widget-sandbox-iframe"]', "sandbox");
		assert.equal(sandboxAttr, "allow-scripts allow-modals");

		const frameA = pageA.frameLocator('[data-testid="widget-sandbox-iframe"]');
		const frameB = pageB.frameLocator('[data-testid="widget-sandbox-iframe"]');

		assert.equal(await frameA.locator("#origin").textContent(), "null");
		assert.equal(await frameA.locator("#parent-blocked").textContent(), "BLOCKED");

		await frameA.locator("#btn-inc").click();
		await pageB.waitForFunction(() => {
			const txt = document.querySelector('[data-testid="widget-state-json"]')?.textContent || "";
			return txt.includes('"count":1');
		});
		await frameB.locator("#state-out").waitFor({ state: "visible" });
		const frameBState = await frameB.locator("#state-out").textContent();
		assert.ok(frameBState?.includes('"count":1'), `Tab B iframe did not receive live state: ${frameBState}`);

		await frameA.locator("#btn-pres").click();
		await pageB.waitForFunction(() => {
			const txt = document.querySelector('[data-testid="widget-presence-json"]')?.textContent || "";
			return txt.includes("Alice") && txt.includes("42");
		});

		await frameA.locator("#btn-send-ok").click();
		await pageA.waitForFunction(() => {
			const txt = document.querySelector('[data-testid="widget-sends-json"]')?.textContent || "[]";
			const arr = JSON.parse(txt);
			return arr.some((s) => typeof s.json === "string" && s.json.includes('"from":"widget"'));
		});
		await frameA.locator("#btn-send-big").click();
		await frameA.locator("#send-out").waitFor();
		const bigRes = await frameA.locator("#send-out").textContent();
		assert.ok(bigRes?.startsWith("REFUSED:"), `SEND_MAX should refuse oversized payload, got ${bigRes}`);

		await frameA.locator("#btn-dl").click();
		await pageA.waitForSelector('[data-testid="widget-download-dialog"]');
		const dlName = await pageA.textContent('[data-testid="widget-download-filename"]');
		assert.ok(dlName?.includes("report.txt") && !dlName.includes(".."), `filename not sanitized: ${dlName}`);
		await pageA.click('[data-testid="widget-download-cancel"]');
		await pageA.waitForFunction(() => !document.querySelector('[data-testid="widget-download-dialog"]'));
		assert.equal(await frameA.locator("#dl-out").textContent(), "CANCELLED");

		const downloadPromise = pageA.waitForEvent("download");
		await frameA.locator("#btn-dl").click();
		await pageA.waitForSelector('[data-testid="widget-download-dialog"]');
		await pageA.click('[data-testid="widget-download-confirm"]');
		const download = await downloadPromise;
		const dlPath = await download.path();
		assert.ok(dlPath, "download path missing");
		assert.equal(readFileSync(dlPath, "utf8"), "hello widget bytes");
		assert.equal(await frameA.locator("#dl-out").textContent(), "SAVED");

		await frameA.locator("#btn-err").click();
		await pageA.waitForFunction(() => {
			const txt = document.querySelector('[data-testid="widget-errors-json"]')?.textContent || "";
			return txt.includes("Widget failed at widget with secret");
		});
		const errJson = await pageA.textContent('[data-testid="widget-errors-json"]');
		assert.ok(!errJson?.includes("/widgets/frame/"), `load token URL leaked into errors: ${errJson}`);

		await pageA.evaluate(() => {
			const evil = document.createElement("iframe");
			evil.id = "hostile-sibling";
			evil.srcdoc = `<script>parent.postMessage({ channel: "pi.html-widgets", kind: "send", id: "spoof-1", json: '{"spoofed":true}' }, "*");</script>`;
			document.body.appendChild(evil);
		});
		await delay(200);
		const sendsAfterSpoof = await pageA.textContent('[data-testid="widget-sends-json"]');
		assert.ok(!sendsAfterSpoof?.includes("spoofed"), `hostile sibling spoof accepted: ${sendsAfterSpoof}`);

		const revokeBob = await fetch(`${baseUrl}/_ultron-roam/widgets/access`, {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify({ widgetId: "e2e-widget", principal: "bob", allow: false }),
		});
		assert.equal(revokeBob.status, 200);
		await pageB.waitForSelector('[data-testid="widget-revoked"]');
		assert.equal(await pageB.locator('[data-testid="widget-sandbox-iframe"]').count(), 0);

		await pageA.goto(`${baseUrl}/home`, { waitUntil: "domcontentloaded" });
		await delay(150);
		const framesAfterNav = await (
			await fetch(`${baseUrl}/_ultron-roam/widgets/frames/e2e-widget`, {
				headers: { "x-roam-principal": "alice" },
			})
		).json();
		assert.equal(framesAfterNav.frames.length, 0, "frame must be closed on navigation");

		await ctxA.close();
		await ctxB.close();

		const benchHtml = build100KiBWidgetHtml();
		assert.ok(Buffer.byteLength(benchHtml, "utf8") >= 102400);
		const benchCreate = await fetch(`${baseUrl}/_ultron-roam/widgets/create`, {
			method: "POST",
			headers: { "Content-Type": "application/json", "x-roam-principal": "owner" },
			body: JSON.stringify({ widgetId: "bench-100k", title: "100KiB Bench", html: benchHtml }),
		});
		assert.equal(benchCreate.status, 200);
		await fetch(`${baseUrl}/_ultron-roam/widgets/state/bench-100k`, {
			method: "POST",
			headers: { "Content-Type": "application/json", "x-roam-principal": "owner" },
			body: JSON.stringify({ ops: [{ op: "set", key: "ready", value: true }] }),
		});

		const benchCtx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
		const benchPage = await benchCtx.newPage();
		const samples = [];
		for (let i = 0; i < 15; i++) {
			await benchPage.goto(`${baseUrl}/widgets?id=bench-100k&version=1&principal=owner`, {
				waitUntil: "domcontentloaded",
			});
			await benchPage.waitForFunction(() => {
				const el = document.querySelector('[data-testid="widget-telemetry"]');
				return Boolean(el && el.getAttribute("data-hydrated-ms"));
			});
			const hydratedMs = Number(
				await benchPage.getAttribute('[data-testid="widget-telemetry"]', "data-hydrated-ms"),
			);
			const benchFrame = benchPage.frameLocator('[data-testid="widget-sandbox-iframe"]');
			await benchFrame.locator("#hydrated").waitFor();
			const hydratedText = await benchFrame.locator("#hydrated").textContent();
			assert.ok(hydratedText?.includes('"ready":true'), `100KiB widget not hydrated: ${hydratedText}`);
			samples.push(Number(hydratedMs.toFixed(2)));
		}
		await benchCtx.close();

		const sorted = [...samples].sort((a, b) => a - b);
		const p50Ms = sorted[Math.floor(sorted.length * 0.5)];
		const p95Ms = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
		const maxMs = sorted[sorted.length - 1];
		assert.ok(p95Ms <= 750.0, `100 KiB widget ready+hydrated p95 ${p95Ms}ms > 750.0ms`);

		console.log(
			JSON.stringify(
				{
					ok: true,
					dualSandboxVerified: true,
					publicHostProxyVerified: true,
					twoTabSyncVerified: true,
					hostileSiblingRejected: true,
					revocationAborted: true,
					bench100KiB: {
						bytes: Buffer.byteLength(benchHtml, "utf8"),
						samples: samples.length,
						capMs: 750.0,
						p50Ms,
						p95Ms,
						maxMs,
					},
				},
				null,
				2,
			),
		);
	} finally {
		await browser.close();
	}
} finally {
	serverProc.kill("SIGTERM");
	await new Promise((resolve) => {
		serverProc.once("exit", () => resolve(undefined));
	});
	rmSync(tmpDir, { recursive: true, force: true });
	if (stderrLog.trim()) console.error("server stderr:", stderrLog.trim());
}
