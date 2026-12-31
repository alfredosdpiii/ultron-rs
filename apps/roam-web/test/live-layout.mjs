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
			srv.close(() => {
				resolve(port);
			});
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
		headers: {
			"Content-Type": "application/json",
			Origin: baseUrl,
		},
		body: JSON.stringify({ token, label: "live-layout-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

async function openAuthenticatedCoding(page, baseUrl, token) {
	await page.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, token);
	await page.goto(`${baseUrl}/coding`, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="coding-workspace"]');
}

async function assertFocusAndChips(page, expectedLeafCount, label) {
	const metrics = await page.evaluate(() => {
		const leaves = Array.from(document.querySelectorAll('[data-pane-leaf="true"]'));
		const focused = leaves.filter((el) => el.getAttribute("data-focused") === "true");
		const chips = Array.from(document.querySelectorAll("[data-chip-id]"));
		const orphanChips = chips.filter((chip) => !chip.closest('[data-pane-leaf="true"]'));
		return {
			leafCount: leaves.length,
			focusedCount: focused.length,
			orphanChipCount: orphanChips.length,
			scrollWidth: document.documentElement.scrollWidth,
			clientWidth: document.documentElement.clientWidth,
		};
	});
	assert.equal(metrics.leafCount, expectedLeafCount, `${label}: expected ${expectedLeafCount} visible leaves, got ${metrics.leafCount}`);
	assert.equal(metrics.focusedCount, 1, `${label}: expected exactly 1 focused visible pane, got ${metrics.focusedCount}`);
	assert.equal(metrics.orphanChipCount, 0, `${label}: found ${metrics.orphanChipCount} orphan chips`);
	assert.ok(
		metrics.scrollWidth <= metrics.clientWidth,
		`${label}: horizontal overflow detected (${metrics.scrollWidth} > ${metrics.clientWidth})`,
	);
}

async function verifyDesktopSplitDragReload(page) {
	await page.waitForSelector('[data-testid="desktop-pane-layout"]');
	await page.click('[data-testid="coding-split-h-btn"]');
	await page.waitForFunction(() => document.querySelectorAll('[data-pane-leaf="true"]').length === 2);
	await page.click('[data-testid="coding-split-v-btn"]');
	await page.waitForFunction(() => document.querySelectorAll('[data-pane-leaf="true"]').length === 3);
	await assertFocusAndChips(page, 3, "desktop-3-way-split");

	const targetPaneId = await page.evaluate(() => {
		const leaves = Array.from(document.querySelectorAll('[data-pane-leaf="true"]'));
		return leaves[leaves.length - 1]?.getAttribute("data-pane-id") ?? "";
	});
	assert.ok(targetPaneId && targetPaneId !== "pane-1", "expected distinct target pane for drag");

	await page.evaluate((destId) => {
		const chip = document.querySelector('[data-testid="pane-chip-chip-files"]');
		const dest = document.querySelector(`[data-testid="pane-leaf-${destId}"]`);
		if (!chip || !dest) throw new Error("missing drag source or destination");
		const dt = new DataTransfer();
		chip.dispatchEvent(new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: dt }));
		dest.dispatchEvent(new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer: dt }));
		dest.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: dt }));
		chip.dispatchEvent(new DragEvent("dragend", { bubbles: true, cancelable: true, dataTransfer: dt }));
	}, targetPaneId);

	await page.waitForFunction(
		(destId) => document.querySelector('[data-testid="pane-chip-chip-files"]')?.getAttribute("data-pane-id") === destId,
		targetPaneId,
	);
	await assertFocusAndChips(page, 3, "desktop-after-drag");

	await page.reload({ waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="desktop-pane-layout"]');
	await page.waitForFunction(() => document.querySelectorAll('[data-pane-leaf="true"]').length === 3);
	const restoredChipPane = await page.getAttribute('[data-testid="pane-chip-chip-files"]', "data-pane-id");
	assert.equal(restoredChipPane, targetPaneId, "moved chip did not restore to target pane after reload");
	await assertFocusAndChips(page, 3, "desktop-after-reload");
	return targetPaneId;
}

async function verifyPhoneNarrowAndBack(page, targetPaneId) {
	await page.setViewportSize({ width: 390, height: 844 });
	await page.waitForSelector('[data-testid="phone-pane-stack"]');
	await assertFocusAndChips(page, 1, "phone-initial");

	await page.click('[data-testid="phone-pane-chip-pane-1"]');
	await page.waitForSelector('[data-testid="pane-leaf-pane-1"]');
	await page.click(`[data-testid="phone-pane-chip-${targetPaneId}"]`);
	await page.waitForSelector(`[data-testid="pane-leaf-${targetPaneId}"]`);

	await page.click('[data-testid="phone-back-btn"]');
	await page.waitForSelector('[data-testid="pane-leaf-pane-1"]');
	await assertFocusAndChips(page, 1, "phone-after-back");

	await page.click('[data-testid="phone-rail-toggle"]');
	await page.waitForSelector('[data-testid="coding-rail"]');
	await page.click('[data-testid="rail-session-sess-files"]');
	await page.waitForFunction(() =>
		document.querySelector('[data-testid="coding-active-session"]')?.textContent?.includes("Files explorer polish"),
	);
	await assertFocusAndChips(page, 1, "phone-after-session-nav");
}

async function verifyDesktopAndPhoneFlow(browser, baseUrl, ownerToken) {
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
	const page = await ctx.newPage();
	const errors = [];
	page.on("pageerror", (err) => errors.push(err.message));

	await openAuthenticatedCoding(page, baseUrl, ownerToken);
	const targetPaneId = await verifyDesktopSplitDragReload(page);
	await verifyPhoneNarrowAndBack(page, targetPaneId);

	assert.deepEqual(errors, [], `unexpected browser errors: ${errors.join("; ")}`);
	await ctx.close();
}

async function runPaneDragPerfBenchmark(browser, baseUrl, ownerToken) {
	const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const page = await ctx.newPage();
	await openAuthenticatedCoding(page, baseUrl, ownerToken);
	await page.waitForSelector('[data-testid="desktop-pane-layout"]');

	for (let i = 0; i < 7; i++) {
		const btn = i % 2 === 0 ? '[data-testid="coding-split-h-btn"]' : '[data-testid="coding-split-v-btn"]';
		await page.click(btn);
	}
	await page.waitForFunction(() => document.querySelectorAll('[data-pane-leaf="true"]').length === 8);

	const intervals = await page.evaluate(async () => {
		const divider = document.querySelector('[data-testid^="pane-divider-"]');
		if (!divider) throw new Error("no split divider found");
		const rect = divider.getBoundingClientRect();
		const startX = rect.left + rect.width / 2;
		const startY = rect.top + rect.height / 2;

		divider.dispatchEvent(
			new PointerEvent("pointerdown", { bubbles: true, cancelable: true, clientX: startX, clientY: startY, pointerId: 1 }),
		);

		const frames = 45;
		const deltas = [];
		let lastTs = performance.now();
		for (let i = 1; i <= frames; i++) {
			const dx = ((i % 2 === 0 ? 1 : -1) * (i * 3)) % 140;
			window.dispatchEvent(
				new PointerEvent("pointermove", { bubbles: true, clientX: startX + dx, clientY: startY, pointerId: 1 }),
			);
			const ts = await new Promise((resolve) => {
				requestAnimationFrame((now) => {
					resolve(now);
				});
			});
			deltas.push(Number((ts - lastTs).toFixed(2)));
			lastTs = ts;
		}
		window.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, clientX: startX, clientY: startY, pointerId: 1 }));
		return deltas.slice(2);
	});

	await ctx.close();
	const sorted = [...intervals].sort((a, b) => a - b);
	const p50Ms = sorted[Math.floor(sorted.length * 0.5)];
	const p95Ms = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
	const maxMs = sorted[sorted.length - 1];
	assert.ok(p95Ms <= 25.0, `8-pane 60 Hz drag p95 ${p95Ms}ms > 25.0ms cap`);
	return { panes: 8, samples: sorted.length, capMs: 25.0, p50Ms, p95Ms, maxMs };
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-layout-e2e-"));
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
	const loginOut = execFileSync(SERVER_BIN, ["login", "--link", "--json"], {
		env: serverEnv,
		encoding: "utf8",
	});
	const loginJson = JSON.parse(loginOut);
	const ownerLinkToken = extractTokenFromUrl(loginJson.url);
	const ownerAuth = await redeemToken(baseUrl, ownerLinkToken, { kind: "owner" });
	const ownerToken = ownerAuth.token;

	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});
	try {
		await verifyDesktopAndPhoneFlow(browser, baseUrl, ownerToken);
		const perf = await runPaneDragPerfBenchmark(browser, baseUrl, ownerToken);
		console.log(JSON.stringify({ ok: true, flow: "desktop-3way-drag-reload-phone-390-back", perf }, null, 2));
	} finally {
		await browser.close();
	}
} finally {
	serverProc.kill("SIGTERM");
	await new Promise((resolve) => {
		serverProc.once("exit", () => {
			resolve(undefined);
		});
	});
	rmSync(tmpDir, { recursive: true, force: true });
	if (stderrLog.trim()) console.error("server stderr:", stderrLog.trim());
}
