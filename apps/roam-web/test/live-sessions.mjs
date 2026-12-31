import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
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
	throw new Error(`roam server did not become healthy at ${baseUrl}: ${lastErr}`);
}

function startMockSseProvider(port) {
	return new Promise((resolve, reject) => {
		const server = http.createServer((req, res) => {
			if (req.method !== "POST" || req.url !== "/stream") {
				res.writeHead(404);
				res.end();
				return;
			}
			let raw = "";
			req.on("data", (chunk) => {
				raw += chunk.toString();
			});
			req.on("end", () => {
				let prompt = "fixture";
				try {
					prompt = JSON.parse(raw).prompt || "fixture";
				} catch {
					prompt = "fixture";
				}
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"Cache-Control": "no-cache",
					Connection: "close",
				});
				res.write(`data: ${JSON.stringify({ type: "text_delta", text: `Streamed reply for: ${prompt}` })}\n\n`);
				res.write(`data: ${JSON.stringify({ type: "usage", usage: { inputTokens: 12, outputTokens: 8 } })}\n\n`);
				res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}\n\n`);
				res.end();
			});
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

function spawnRoamServer(port, env) {
	const proc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
		env,
		stdio: ["ignore", "pipe", "pipe"],
	});
	return proc;
}

async function stopProc(proc) {
	if (!proc || proc.exitCode !== null) return;
	proc.kill("SIGTERM");
	for (let i = 0; i < 40; i++) {
		if (proc.exitCode !== null) return;
		await delay(50);
	}
	proc.kill("SIGKILL");
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-sessions-e2e-"));
const serverPort = await pickFreePort();
const providerPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const providerUrl = `http://127.0.0.1:${providerPort}/stream`;

const providerServer = await startMockSseProvider(providerPort);
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

let serverProc = spawnRoamServer(serverPort, serverEnv);
let browser;

try {
	await waitForHealth(baseUrl);
	const loginJson = JSON.parse(
		execFileSync(SERVER_BIN, ["login", "--link", "--json"], { env: serverEnv, encoding: "utf8" }),
	);
	const tokenIdx = loginJson.url.indexOf("#token=");
	assert.ok(tokenIdx !== -1, `missing #token= in ${loginJson.url}`);
	const ownerLinkToken = loginJson.url.slice(tokenIdx + "#token=".length).trim();

	const redeemRes = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Origin: baseUrl },
		body: JSON.stringify({ token: ownerLinkToken, label: "live-sessions-e2e", kind: "owner" }),
	});
	const ownerAuth = await redeemRes.json();
	assert.equal(redeemRes.status, 200, `redeem failed: ${JSON.stringify(ownerAuth)}`);
	const ownerToken = ownerAuth.token;

	browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});

	const ctx = await browser.newContext({ viewport: { width: 1280, height: 860 } });
	const page = await ctx.newPage();
	const pageErrors = [];
	page.on("pageerror", (err) => pageErrors.push(err.message));

	await page.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, ownerToken);

	const sessionsUrl = `${baseUrl}/sessions?providerUrl=${encodeURIComponent(providerUrl)}`;
	await page.goto(sessionsUrl, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="sessions-view"]');

	await page.fill('[data-testid="session-name-input"]', "Alpha Workspace");
	await page.fill('[data-testid="session-folder-input"]', "/repo/alpha");
	await page.click('[data-testid="session-create-btn"]');
	await page.waitForFunction(() => document.querySelectorAll('[data-testid^="session-row-"]').length === 1);

	await page.fill('[data-testid="session-name-input"]', "Beta Sibling");
	await page.fill('[data-testid="session-folder-input"]', "/repo/beta");
	await page.click('[data-testid="session-create-btn"]');
	await page.waitForFunction(() => document.querySelectorAll('[data-testid^="session-row-"]').length === 2);

	const rows = await page.locator('[data-testid^="session-row-"]').all();
	const rowMeta = [];
	for (const row of rows) {
		const id = await row.getAttribute("data-session-id");
		const text = await row.innerText();
		rowMeta.push({ id, text });
	}
	const alpha = rowMeta.find((r) => r.text.includes("Alpha Workspace"));
	const beta = rowMeta.find((r) => r.text.includes("Beta Sibling"));
	assert.ok(alpha && beta, `expected both sessions, got ${JSON.stringify(rowMeta)}`);

	await page.waitForFunction(
		([aId, bId]) => {
			const a = document.querySelector(`[data-testid="session-ws-status-${aId}"]`)?.textContent ?? "";
			const b = document.querySelector(`[data-testid="session-ws-status-${bId}"]`)?.textContent ?? "";
			return a.includes("ws:connected") && b.includes("ws:connected");
		},
		[alpha.id, beta.id],
		{ timeout: 5000 },
	);

	await page.click(`[data-testid="session-select-${alpha.id}"]`);
	await page.fill('[data-testid="session-prompt-input"]', "persist across restart");
	await page.click('[data-testid="session-submit-btn"]');
	await page.waitForFunction(
		() =>
			document
				.querySelector('[data-testid="session-history-list"]')
				?.textContent?.includes("Streamed reply for: persist across restart"),
		null,
		{ timeout: 5000 },
	);

	await page.click(`[data-testid="session-apply-${alpha.id}"]`);
	await page.waitForFunction(
		(aId) =>
			document.querySelector(`[data-testid="session-ws-status-${aId}"]`)?.textContent?.includes("epoch:2"),
		alpha.id,
		{ timeout: 5000 },
	);

	const betaBeforeRestart = await (
		await fetch(`${baseUrl}/_ultron-roam/sessions/${beta.id}`, {
			headers: { Authorization: `Bearer ${ownerToken}` },
		})
	).json();

	await stopProc(serverProc);
	serverProc = spawnRoamServer(serverPort, serverEnv);
	await waitForHealth(baseUrl);

	await page.goto(sessionsUrl, { waitUntil: "domcontentloaded" });
	await page.waitForFunction(() => document.querySelectorAll('[data-testid^="session-row-"]').length === 2);

	await page.click(`[data-testid="session-subscribe-${alpha.id}"]`);
	await page.click(`[data-testid="session-subscribe-${beta.id}"]`);
	await page.click(`[data-testid="session-select-${alpha.id}"]`);

	await page.waitForFunction(
		() =>
			document
				.querySelector('[data-testid="session-history-list"]')
				?.textContent?.includes("Streamed reply for: persist across restart"),
		null,
		{ timeout: 5000 },
	);

	await page.click(`[data-testid="session-remove-${alpha.id}"]`);
	await page.waitForFunction(() => document.querySelectorAll('[data-testid^="session-row-"]').length === 1);

	const betaAfterRemove = await (
		await fetch(`${baseUrl}/_ultron-roam/sessions/${beta.id}`, {
			headers: { Authorization: `Bearer ${ownerToken}` },
		})
	).json();
	assert.equal(betaAfterRemove.session.status, "active");
	assert.equal(betaAfterRemove.session.activeBranchId, betaBeforeRestart.session.activeBranchId);
	assert.equal(betaAfterRemove.session.placement.folderPath, betaBeforeRestart.session.placement.folderPath);
	assert.equal(betaAfterRemove.session.activeEpoch, betaBeforeRestart.session.activeEpoch);
	assert.equal(betaAfterRemove.recentHistory.totalEntries, betaBeforeRestart.recentHistory.totalEntries);

	const alphaAccessAfterRemove = await (
		await fetch(`${baseUrl}/_ultron-roam/sessions/${alpha.id}/access?action=subscribe`, {
			headers: { Authorization: `Bearer ${ownerToken}` },
		})
	).json();
	assert.equal(alphaAccessAfterRemove.allowed, false);
	assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);

	console.log("PR-33 live Chromium E2E passed: 2 sessions subscribed, turn streamed, apply coordinated, restart survived, remove stopped worker with zero sibling impact.");
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	providerServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
}
