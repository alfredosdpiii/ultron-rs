import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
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
		const versions = readdirSync(miseBase).sort().reverse();
		for (const ver of versions) {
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

function extractTokenFromUrl(url) {
	const hashIdx = url.indexOf("#token=");
	assert.ok(hashIdx !== -1, `missing #token= in ${url}`);
	return url.slice(hashIdx + "#token=".length).trim();
}

async function redeemToken(baseUrl, token, extra = {}) {
	const res = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Origin: baseUrl },
		body: JSON.stringify({ token, label: "live-drawing-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

async function openBoardPage(ctx, baseUrl, token, query, viewport) {
	const page = await ctx.newPage();
	await page.setViewportSize(viewport);
	await page.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, token);
	await page.goto(`${baseUrl}/canvas?${query}`, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="canvas-board-view"]');
	await page.waitForFunction(() => Boolean(window.__roamCanvas));
	return page;
}

async function clickCanvasAt(page, offsetX, offsetY) {
	const svg = page.locator('[data-testid="canvas-board-svg"]');
	await svg.scrollIntoViewIfNeeded();
	await svg.hover({ position: { x: offsetX, y: offsetY } });
	await svg.click({ position: { x: offsetX, y: offsetY } });
}

async function verifyDualViewportCollaboration(browser, baseUrl, ownerToken) {
	const ctx = await browser.newContext();
	const errors = [];
	const boardId = "e2e-live-board";
	const desktop = await openBoardPage(ctx, baseUrl, ownerToken, `board=${boardId}&peer=peer-desktop&label=Desktop`, {
		width: 1280,
		height: 800,
	});
	const phone = await openBoardPage(ctx, baseUrl, ownerToken, `board=${boardId}&peer=peer-phone&label=Phone`, {
		width: 390,
		height: 844,
	});
	desktop.on("pageerror", (err) => errors.push(`desktop: ${err.message}`));
	phone.on("pageerror", (err) => errors.push(`phone: ${err.message}`));

	await desktop.click('[data-testid="canvas-tool-rect"]');
	await phone.click('[data-testid="canvas-tool-ellipse"]');

	await Promise.all([clickCanvasAt(desktop, 140, 120), clickCanvasAt(phone, 120, 160)]);
	await desktop.waitForSelector('[data-testid="canvas-cursor-peer-phone"]');
	await phone.waitForSelector('[data-testid="canvas-cursor-peer-desktop"]');

	await desktop.click('[data-testid="canvas-agent-edit-btn"]');
	await desktop.waitForFunction(() => document.querySelectorAll('[data-element-source="agent"]').length >= 1);
	await phone.waitForFunction(() => document.querySelectorAll('[data-element-source="agent"]').length >= 1);

	await phone.click('[data-testid="canvas-connection-toggle"]');
	await phone.waitForFunction(
		() => document.querySelector('[data-testid="canvas-connection-status"]')?.textContent === "offline",
	);
	await desktop.waitForFunction(() => !document.querySelector('[data-testid="canvas-cursor-peer-phone"]'));

	await phone.click('[data-testid="canvas-tool-pen"]');
	await clickCanvasAt(phone, 80, 220);
	await desktop.click('[data-testid="canvas-tool-arrow"]');
	await clickCanvasAt(desktop, 260, 200);

	await phone.click('[data-testid="canvas-connection-toggle"]');
	await phone.waitForFunction(
		() => document.querySelector('[data-testid="canvas-connection-status"]')?.textContent === "online",
	);
	await desktop.waitForFunction(() => (window.__roamCanvas?.getNormalizedScene().length ?? 0) === 5);
	await phone.waitForFunction(() => (window.__roamCanvas?.getNormalizedScene().length ?? 0) === 5);

	await Promise.all([desktop.reload({ waitUntil: "domcontentloaded" }), phone.reload({ waitUntil: "domcontentloaded" })]);
	await Promise.all([
		desktop.waitForFunction(() => (window.__roamCanvas?.getNormalizedScene().length ?? 0) === 5),
		phone.waitForFunction(() => (window.__roamCanvas?.getNormalizedScene().length ?? 0) === 5),
	]);

	const desktopState = await desktop.evaluate(() => ({
		scene: window.__roamCanvas.getNormalizedScene(),
		snap: window.__roamCanvas.getSnapshot(),
		json: window.__roamCanvas.getExportJson(),
		svg: window.__roamCanvas.getExportSvg(),
		cursors: window.__roamCanvas.getCursors(),
	}));
	const phoneState = await phone.evaluate(() => ({
		scene: window.__roamCanvas.getNormalizedScene(),
		snap: window.__roamCanvas.getSnapshot(),
		json: window.__roamCanvas.getExportJson(),
		svg: window.__roamCanvas.getExportSvg(),
		cursors: window.__roamCanvas.getCursors(),
	}));

	assert.deepEqual(desktopState.scene, phoneState.scene, "normalized scenes must match identically after reload");
	assert.deepEqual(desktopState.snap.elements, phoneState.snap.elements, "snapshot elements must match identically");
	assert.equal("cursors" in desktopState.snap, false, "snapshot must not contain cursors");
	assert.equal(desktopState.json.includes("cursor"), false, "JSON export must contain zero cursor state");
	assert.equal(desktopState.svg.includes("cursor"), false, "SVG export must contain zero cursor state");
	assert.equal(desktopState.cursors.length, 0, "disconnected/reloaded cursors must not persist");

	await desktop.click('[data-testid="canvas-role-toggle"]');
	await desktop.waitForSelector('[data-testid="canvas-readonly-banner"]');
	await clickCanvasAt(desktop, 200, 260);
	const countAfterBlocked = await desktop.evaluate(() => window.__roamCanvas.getNormalizedScene().length);
	assert.equal(countAfterBlocked, 5, "read-only desktop must reject local edits");

	await clickCanvasAt(phone, 150, 260);
	await desktop.waitForFunction(() => (window.__roamCanvas?.getNormalizedScene().length ?? 0) === 6);

	assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join("; ")}`);
	await ctx.close();
	return { convergedElements: 6, reloadedSceneElements: desktopState.scene.length };
}

async function runRemoteCursorPerfBenchmark(browser, baseUrl, ownerToken) {
	const ctx = await browser.newContext();
	const page = await openBoardPage(ctx, baseUrl, ownerToken, "board=perf-1000-board&peer=peer-bench&label=Bench", {
		width: 1280,
		height: 800,
	});
	const seeded = await page.evaluate(() => window.__roamCanvas.seedElements(1000));
	assert.equal(seeded, 1000, "expected 1000 seeded elements");
	await page.waitForFunction(() => document.querySelectorAll('[data-testid="canvas-elements-layer"] > *').length === 1000);

	const samples = await page.evaluate(async () => {
		const peerIds = ["peer-1", "peer-2", "peer-3", "peer-4", "peer-5"];
		const colors = ["#dc2626", "#2563eb", "#16a34a", "#d97706", "#7c3aed"];
		for (let i = 0; i < peerIds.length; i++) {
			window.__roamCanvas.injectRemoteCursor(peerIds[i], 40 + i * 30, 40, colors[i], `Peer ${i + 1}`, "mouse");
		}
		await new Promise((r) => { requestAnimationFrame(() => { requestAnimationFrame(() => { r(undefined); }); }); });

		const latencies = [];
		for (let iter = 0; iter < 50; iter++) {
			const idx = iter % peerIds.length;
			const pid = peerIds[idx];
			const nextX = 60 + ((iter * 17) % 600);
			const nextY = 50 + ((iter * 13) % 350);
			const t0 = performance.now();
			window.__roamCanvas.injectRemoteCursor(pid, nextX, nextY, colors[idx], `Peer ${idx + 1}`, "mouse");
			await new Promise((resolve) => {
				const check = () => {
					const el = document.querySelector(`[data-testid="canvas-cursor-${pid}"]`);
					if (el && Number(el.getAttribute("data-x")) === nextX && Number(el.getAttribute("data-y")) === nextY) {
						resolve(undefined);
						return;
					}
					requestAnimationFrame(check);
				};
				requestAnimationFrame(check);
			});
			latencies.push(performance.now() - t0);
		}
		return latencies;
	});

	await ctx.close();
	const sorted = [...samples].sort((a, b) => a - b);
	const p50Ms = Number(sorted[Math.floor(sorted.length * 0.5)].toFixed(2));
	const p95Ms = Number(sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)].toFixed(2));
	const maxMs = Number(sorted[sorted.length - 1].toFixed(2));
	assert.ok(p95Ms <= 100.0, `remote cursor-to-paint p95 ${p95Ms}ms exceeded 100.0ms cap`);
	return { peers: 5, elements: 1000, samples: sorted.length, capMs: 100.0, p50Ms, p95Ms, maxMs };
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-drawing-e2e-"));
const port = await pickFreePort();
const baseUrl = `http://127.0.0.1:${port}`;
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
	env: serverEnv,
	stdio: ["ignore", "pipe", "pipe"],
});

let stderrLog = "";
serverProc.stderr.on("data", (chunk) => {
	stderrLog += chunk.toString();
});

try {
	await waitForHealth(baseUrl);
	const loginOut = execFileSync(SERVER_BIN, ["login", "--link", "--json"], { env: serverEnv, encoding: "utf8" });
	const ownerAuth = await redeemToken(baseUrl, extractTokenFromUrl(JSON.parse(loginOut).url), { kind: "owner" });

	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});
	try {
		const collab = await verifyDualViewportCollaboration(browser, baseUrl, ownerAuth.token);
		const perf = await runRemoteCursorPerfBenchmark(browser, baseUrl, ownerAuth.token);
		console.log(JSON.stringify({ ok: true, flow: "dual-viewport-phone-390-desktop-1280-agent-reconnect-reload", collab, perf }, null, 2));
	} finally {
		await browser.close();
	}
} finally {
	serverProc.kill("SIGTERM");
	await new Promise((resolve) => { serverProc.once("exit", () => { resolve(undefined); }); });
	rmSync(tmpDir, { recursive: true, force: true });
	if (stderrLog.trim()) console.error("server stderr:", stderrLog.trim());
}
