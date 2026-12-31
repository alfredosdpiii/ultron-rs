import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const REPO_ROOT = path.resolve(WEB_ROOT, "../..");
const SERVER_BIN = path.join(REPO_ROOT, "target/debug/ultron-roam");
const GUEST_HOST = path.join(REPO_ROOT, "packages/roam-sdk/src/node/guest-host.mjs");

function resolvePlaywrightEntry() {
	if (process.env.PLAYWRIGHT_ENTRY && existsSync(process.env.PLAYWRIGHT_ENTRY)) {
		return process.env.PLAYWRIGHT_ENTRY;
	}
	const miseBase = path.join(os.homedir(), ".local/share/mise/installs/npm-playwright");
	if (existsSync(miseBase)) {
		const versions = readdirSync(miseBase).sort().reverse();
		for (const ver of versions) {
			const candidate = path.join(miseBase, ver, "lib/node_modules/playwright/index.mjs");
			if (existsSync(candidate)) return candidate;
		}
	}
	return "playwright";
}

function resolveChromiumExec() {
	if (process.env.CHROMIUM_EXEC && existsSync(process.env.CHROMIUM_EXEC)) {
		return process.env.CHROMIUM_EXEC;
	}
	for (const candidate of ["/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/google-chrome"]) {
		if (existsSync(candidate)) return candidate;
	}
	return undefined;
}

async function pickFreePort() {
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
	throw new Error(`ultron-roam did not become healthy at ${baseUrl}: ${lastErr}`);
}

const pwEntry = resolvePlaywrightEntry();
const { chromium } = await import(pwEntry.startsWith("/") ? pathToFileURL(pwEntry).href : pwEntry);

assert.equal(existsSync(SERVER_BIN), true, `expected built binary at ${SERVER_BIN}`);
assert.equal(existsSync(GUEST_HOST), true, `expected guest host at ${GUEST_HOST}`);

const tempBase = mkdtempSync(path.join(os.tmpdir(), "roam-pr17-e2e-"));
const pluginDir = path.join(tempBase, "acme-live");
const badPluginDir = path.join(tempBase, "bad-plugin");
const instanceDir = path.join(tempBase, "instance");

let serverProc;
let browser;
let serverLog = "";

try {
	const newRes = spawnSync(
		SERVER_BIN,
		["plugin", "new", pluginDir, "--name", "acme.live", "--title", "Live Tally", "--json"],
		{ encoding: "utf8" },
	);
	assert.equal(newRes.status, 0, `plugin new failed: ${newRes.stderr}`);
	const newReport = JSON.parse(newRes.stdout);
	assert.equal(newReport.ok, true);
	assert.equal(newReport.name, "acme.live");

	const checkValid = spawnSync(SERVER_BIN, ["plugin", "check", pluginDir, "--json"], { encoding: "utf8" });
	assert.equal(checkValid.status, 0, `valid plugin check failed: ${checkValid.stdout}`);
	assert.deepEqual(JSON.parse(checkValid.stdout), []);

	const badNew = spawnSync(
		SERVER_BIN,
		["plugin", "new", badPluginDir, "--name", "acme.broken", "--json"],
		{ encoding: "utf8" },
	);
	assert.equal(badNew.status, 0);
	writeFileSync(
		path.join(badPluginDir, "plugin.json"),
		JSON.stringify({ name: "pi.illegal", version: "0.1.0", title: "Bad", description: "Bad", requires: [] }),
	);
	const checkInvalid = spawnSync(SERVER_BIN, ["plugin", "check", badPluginDir, "--json"], { encoding: "utf8" });
	assert.equal(checkInvalid.status, 1, "invalid plugin check must exit 1 offline");

	const port = await pickFreePort();
	const baseUrl = `http://127.0.0.1:${port}`;
	serverProc = spawn(
		SERVER_BIN,
		["server", "--dir", instanceDir, "--port", String(port), "--host", "127.0.0.1", "--no-open"],
		{
			env: {
				...process.env,
				ULTRON_ROAM_TRUSTED_PLUGINS: pluginDir,
				ULTRON_ROAM_GUEST_HOST: GUEST_HOST,
			},
			stdio: ["ignore", "pipe", "pipe"],
		},
	);
	serverProc.stdout.on("data", (d) => { serverLog += d.toString(); });
	serverProc.stderr.on("data", (d) => { serverLog += d.toString(); });

	await waitForHealth(baseUrl);

	const listRes = await fetch(`${baseUrl}/_ultron-roam/plugins/third-party`);
	assert.equal(listRes.status, 200);
	const listJson = await listRes.json();
	assert.equal(listJson.plugins.length, 1);
	assert.equal(listJson.plugins[0].pluginId, "acme.live");

	const executablePath = resolveChromiumExec();
	browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
	const page = await browser.newPage();
	const pageErrors = [];
	page.on("pageerror", (err) => pageErrors.push(String(err)));

	await page.goto(`${baseUrl}/_ultron-roam/plugins/acme.live/view`, { waitUntil: "networkidle" });
	await page.waitForFunction(() => document.querySelector("main")?.dataset.renderCount === "1");

	const initialCount = await page.textContent('[data-testid="count"]');
	const initialRev = await page.textContent('[data-testid="revision"]');
	assert.equal(initialCount, "0");
	assert.equal(initialRev, "0");

	await page.click('[data-testid="action-btn"]');
	await page.waitForFunction(() => document.querySelector("main")?.dataset.revision === "1");

	const afterActionCount = await page.textContent('[data-testid="count"]');
	const afterActionRev = await page.textContent('[data-testid="revision"]');
	const afterActionSummary = await page.textContent('[data-testid="offer-summary"]');
	const afterActionRenderCount = await page.getAttribute("main", "data-render-count");
	assert.equal(afterActionCount, "1");
	assert.equal(afterActionRev, "1");
	assert.equal(afterActionSummary, "count=1");
	assert.equal(afterActionRenderCount, "2");

	await page.click('[data-testid="offer-btn"]');
	await delay(100);
	const afterOfferRev = await page.textContent('[data-testid="revision"]');
	const afterOfferSummary = await page.textContent('[data-testid="offer-summary"]');
	const afterOfferRenderCount = await page.getAttribute("main", "data-render-count");
	assert.equal(afterOfferRev, "1");
	assert.equal(afterOfferSummary, "count=1");
	assert.equal(afterOfferRenderCount, "2");
	assert.deepEqual(pageErrors, []);

	console.log(
		JSON.stringify({
			ok: true,
			pluginId: "acme.live",
			validCheckExit: checkValid.status,
			invalidCheckExit: checkInvalid.status,
			afterActionCount,
			afterActionRev,
			afterActionSummary,
			afterActionRenderCount,
			afterOfferRev,
			pageErrors: pageErrors.length,
		}),
	);
} catch (err) {
	console.error("SERVER_LOG:", serverLog);
	throw err;
} finally {
	if (browser) await browser.close();
	if (serverProc && !serverProc.killed) {
		serverProc.kill("SIGTERM");
		await delay(200);
	}
	rmSync(tempBase, { recursive: true, force: true });
}
