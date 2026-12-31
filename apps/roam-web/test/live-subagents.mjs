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

function startStreamingMockProvider(port) {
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
				res.write(`data: ${JSON.stringify({ type: "text_delta", text: `Stream reply for ${prompt}` })}\n\n`);
				res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}\n\n`);
				res.end();
			});
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
	return Number(sorted[idx].toFixed(2));
}

function spawnRoamServer(port, env) {
	return spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
		env,
		stdio: ["ignore", "pipe", "pipe"],
	});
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

async function setPageToken(page, baseUrl, token) {
	await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });
	await page.evaluate((tok) => {
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, token);
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-subagents-e2e-"));
const serverPort = await pickFreePort();
const providerPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const providerUrl = `http://127.0.0.1:${providerPort}/stream`;

const providerServer = await startStreamingMockProvider(providerPort);
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

const serverProc = spawnRoamServer(serverPort, serverEnv);
let browser;

try {
	await waitForHealth(baseUrl);
	const loginJson = JSON.parse(
		execFileSync(SERVER_BIN, ["login", "--link", "--json"], { env: serverEnv, encoding: "utf8" }),
	);
	const tokenIdx = loginJson.url.indexOf("#token=");
	assert.ok(tokenIdx !== -1, `missing #token= in ${loginJson.url}`);
	const linkToken = loginJson.url.slice(tokenIdx + "#token=".length).trim();

	const redeemRes = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ token: linkToken, label: "pr41-e2e" }),
	});
	assert.equal(redeemRes.status, 200);
	const { token: ownerToken } = await redeemRes.json();

	const createRes = await fetch(`${baseUrl}/_ultron-roam/sessions`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
		body: JSON.stringify({ name: "PR-41 Parent Session", folderPath: ".", model: "roam-pro" }),
	});
	assert.equal(createRes.status, 201);
	const { session } = await createRes.json();

	const seedRes = await fetch(`${baseUrl}/_ultron-roam/sessions/${session.id}/submit`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
		body: JSON.stringify({ prompt: "Parent context turn", providerUrl }),
	});
	assert.equal(seedRes.status, 200);

	browser = await chromium.launch({ executablePath: CHROMIUM_EXEC, headless: true });
	const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 } });
	const page = await phoneCtx.newPage();
	const pageErrors = [];
	page.on("pageerror", (err) => pageErrors.push(err.message));

	await setPageToken(page, baseUrl, ownerToken);
	const subagentsUrl = `${baseUrl}/subagents?parentSessionId=${encodeURIComponent(session.id)}`;
	await page.goto(subagentsUrl, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="subagents-view"]');

	const seeds = [
		["child-alpha", "inspect streaming fixture logs"],
		["child-beta", "verify narrower grants"],
	];
	for (let idx = 0; idx < seeds.length; idx++) {
		const [name, task] = seeds[idx];
		await page.fill('[data-testid="subagent-name-input"]', name);
		await page.fill('[data-testid="subagent-task-input"]', task);
		await page.click('[data-testid="subagent-start-btn"]');
		try {
			await page.waitForFunction(
				(n) => document.querySelectorAll('[data-subagent-card="true"]').length >= n,
				idx + 1,
				{ timeout: 5000 },
			);
		} catch (err) {
			const diag = await page.evaluate(() => ({
				err: document.querySelector('[data-testid="subagents-error"]')?.textContent ?? null,
				cards: document.querySelectorAll('[data-subagent-card="true"]').length,
				html: document.querySelector('[data-testid="subagents-view"]')?.textContent?.slice(0, 400) ?? "",
			}));
			throw new Error(`start child ${name} failed: ${JSON.stringify(diag)} (${err})`);
		}
	}

	const childIds = await page.evaluate(() =>
		Array.from(document.querySelectorAll('[data-subagent-card="true"]')).map((el) => el.getAttribute("data-child-id")),
	);
	assert.equal(childIds.length, 2);

	await page.click(`[data-testid="subagent-open-${childIds[0]}"]`);
	await page.waitForSelector(`[data-testid="subagents-child-pane"][data-child-id="${childIds[0]}"]`);
	const phoneMetrics = await page.evaluate(() => ({
		scrollWidth: document.documentElement.scrollWidth,
		clientWidth: document.documentElement.clientWidth,
		taskText: document.querySelector('[data-testid="child-pane-task"]')?.textContent ?? "",
		grantsText: document.querySelector('[data-testid="child-pane-grants"]')?.textContent ?? "",
	}));
	assert.ok(
		phoneMetrics.scrollWidth <= phoneMetrics.clientWidth + 2,
		`phone horizontal overflow: scrollWidth=${phoneMetrics.scrollWidth} > clientWidth=${phoneMetrics.clientWidth}`,
	);
	assert.ok(phoneMetrics.taskText.includes("inspect streaming fixture logs"));
	assert.ok(phoneMetrics.grantsText.includes("2/3 parent grants"));

	await page.click(`[data-testid="pane-tab-${childIds[1]}"]`);
	await page.waitForSelector(`[data-testid="subagents-child-pane"][data-child-id="${childIds[1]}"]`);
	await page.click('[data-testid="pane-tab-main"]');
	await page.waitForSelector('[data-testid="subagents-main-pane"]');

	await page.click('[data-testid="subagents-cancel-parent-btn"]');
	await page.waitForFunction(() => {
		const cards = Array.from(document.querySelectorAll('[data-subagent-card="true"]'));
		return cards.length === 2 && cards.every((c) => c.getAttribute("data-state") === "cancelled");
	});

	await page.reload({ waitUntil: "domcontentloaded" });
	await page.waitForFunction(() => document.querySelectorAll('[data-subagent-card="true"]').length === 2);

	const reloadedCards = await page.evaluate(() =>
		Array.from(document.querySelectorAll('[data-subagent-card="true"]')).map((el) => ({
			childId: el.getAttribute("data-child-id"),
			state: el.getAttribute("data-state"),
			transitions: Number(el.getAttribute("data-terminal-transitions") ?? "0"),
		})),
	);
	assert.equal(reloadedCards.length, 2);
	for (const card of reloadedCards) {
		assert.equal(card.state, "cancelled");
		assert.equal(card.transitions, 1, `expected single terminal transition for ${card.childId}`);
	}

	const listRes = await fetch(`${baseUrl}/_ultron-roam/children/list?parentSessionId=${encodeURIComponent(session.id)}`, {
		headers: { Authorization: `Bearer ${ownerToken}` },
	});
	assert.equal(listRes.status, 200);
	const listBody = await listRes.json();
	assert.equal(listBody.children.length, 2);
	assert.ok(listBody.children.every((c) => c.state === "cancelled" && c.resultRef?.status === "cancelled"));

	const statusRes = await fetch(`${baseUrl}/_ultron-roam/children/status`, {
		headers: { Authorization: `Bearer ${ownerToken}` },
	});
	assert.equal(statusRes.status, 200);
	const statusBody = await statusRes.json();
	assert.equal(statusBody.status.activeRunning, 0);
	assert.equal(statusBody.status.activeTasks, 0);
	assert.equal(statusBody.status.orphanRunning, 0);

	const perfParentId = "perf-parent-8-children";
	await page.goto(`${baseUrl}/subagents?parentSessionId=${encodeURIComponent(perfParentId)}`, {
		waitUntil: "domcontentloaded",
	});
	await page.waitForSelector('[data-testid="subagents-view"]');

	const latenciesMs = [];
	for (let i = 1; i <= 8; i++) {
		await page.fill('[data-testid="subagent-name-input"]', `perf-child-${i}`);
		await page.fill('[data-testid="subagent-task-input"]', `benchmark task ${i}`);
		const expectedCount = i;
		const elapsed = await page.evaluate(async (targetCount) => {
			const t0 = performance.now();
			const btn = document.querySelector('[data-testid="subagent-start-btn"]');
			btn.click();
			await new Promise((resolve, reject) => {
				const deadline = performance.now() + 5000;
				function poll() {
					if (document.querySelectorAll('[data-subagent-card="true"]').length >= targetCount) {
						resolve(undefined);
						return;
					}
					if (performance.now() > deadline) {
						reject(new Error(`timed out waiting for ${targetCount} cards`));
						return;
					}
					requestAnimationFrame(poll);
				}
				requestAnimationFrame(poll);
			});
			return performance.now() - t0;
		}, expectedCount);
		latenciesMs.push(elapsed);
	}

	const sorted = [...latenciesMs].sort((a, b) => a - b);
	const p50 = percentile(sorted, 50);
	const p95 = percentile(sorted, 95);
	console.log(`PR-41 8-child start->card latency: p50=${p50} ms, p95=${p95} ms (samples=${sorted.map((v) => v.toFixed(1)).join(", ")})`);
	assert.ok(p95 <= 500.0, `p95 latency ${p95} ms exceeded 500.0 ms cap`);
	assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);

	console.log("live-subagents E2E PASSED");
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	providerServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
}
