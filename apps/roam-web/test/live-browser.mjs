import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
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
const PLAYWRIGHT_ENTRY = "/home/bryan/.local/share/mise/installs/npm-playwright/1.64.1/lib/node_modules/playwright/index.mjs";
const CHROMIUM_EXEC = "/usr/bin/chromium";

const { chromium } = await import(pathToFileURL(PLAYWRIGHT_ENTRY).href);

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

async function readServerMetrics(baseUrl) {
	const res = await fetch(`${baseUrl}/_chord/web/metrics`);
	assert.equal(res.status, 200);
	return await res.json();
}

async function waitForServerHolds(baseUrl, expected, maxAttempts = 100) {
	for (let attempt = 0; attempt < maxAttempts; attempt++) {
		const metrics = await readServerMetrics(baseUrl);
		if (metrics.activeHolds === expected) return metrics;
		await delay(50);
	}
	const last = await readServerMetrics(baseUrl);
	assert.equal(last.activeHolds, expected, `expected server activeHolds=${expected}, got ${last.activeHolds}`);
	return last;
}

async function verifyViewport(browser, baseUrl, viewport, label) {
	const context = await browser.newContext({ viewport });
	const page = await context.newPage();
	const pageErrors = [];
	const cspErrors = [];
	page.on("pageerror", (err) => pageErrors.push(err.message));
	page.on("console", (msg) => {
		if (msg.type() === "error" && msg.text().includes("Content Security Policy")) {
			cspErrors.push(msg.text());
		}
	});

	await page.goto(`${baseUrl}/fixture/alpha`, { waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="fixture-alpha"]');
	await page.waitForFunction(() => document.querySelector('[data-testid="conn-state"]')?.textContent === "Connected");

	const peer = await page.evaluate(() => window.__ROAM_PEER_CHECK__);
	assert.equal(peer.singletonOk, true, `${label}: duplicate React or SDK detected`);

	const overflowAlpha = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
	assert.equal(overflowAlpha, true, `${label}: horizontal overflow on /fixture/alpha`);

	const manifestStatus = await page.evaluate(async () => (await fetch("/manifest.webmanifest?v=3")).status);
	assert.equal(manifestStatus, 200, `${label}: manifest.webmanifest must return 200`);

	const swReg = await page.evaluate(async () => {
		const reg = await navigator.serviceWorker.getRegistration("/");
		return reg ? { scope: reg.scope } : null;
	});
	assert.ok(swReg && swReg.scope.endsWith("/"), `${label}: /sw.js must be registered at scope /`);

	await waitForServerHolds(baseUrl, 1);

	await page.click('a[href="/fixture/beta"]');
	await page.waitForSelector('[data-testid="fixture-beta"]');
	assert.equal(new URL(page.url()).pathname, "/fixture/beta");

	const focusedHeading = await page.evaluate(() => document.activeElement?.getAttribute("data-roam-route-heading"));
	assert.equal(focusedHeading, "true", `${label}: keyboard focus must move to route heading`);

	const overflowBeta = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
	assert.equal(overflowBeta, true, `${label}: horizontal overflow on /fixture/beta`);

	await page.reload({ waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="fixture-beta"]');
	await page.waitForFunction(() => document.querySelector('[data-testid="conn-state"]')?.textContent === "Connected");

	await page.goBack();
	await page.waitForSelector('[data-testid="fixture-alpha"]');
	await page.goForward();
	await page.waitForSelector('[data-testid="fixture-beta"]');

	await page.click('[data-testid="trigger-fault-btn"]');
	await page.waitForSelector('[data-testid="facet-error-boundary"]');
	assert.equal(await page.isVisible('[data-testid="fixture-beta"]'), true, `${label}: working page must survive facet fault`);
	await waitForServerHolds(baseUrl, 1);

	await page.click('a[href="/"]');
	await page.waitForSelector('[data-testid="home-view"]');
	const clientSubsHome = await page.evaluate(() => window.__ROAM_CLIENT__?.activeSubscriptionCount());
	assert.equal(clientSubsHome, 0, `${label}: client active subscriptions must return to 0 on home`);
	await waitForServerHolds(baseUrl, 0);

	await page.click('[data-testid="disconnect-btn"]');
	await page.waitForFunction(() => document.querySelector('[data-testid="conn-state"]')?.textContent === "Offline");
	await page.click('[data-testid="reconnect-btn"]');
	await page.waitForFunction(() => document.querySelector('[data-testid="conn-state"]')?.textContent === "Connected");

	assert.equal(cspErrors.length, 0, `${label}: CSP errors detected: ${cspErrors.join("; ")}`);
	assert.equal(pageErrors.length, 0, `${label}: uncaught page errors: ${pageErrors.join("; ")}`);
	await context.close();
	await waitForServerHolds(baseUrl, 0);
}

async function runLiveUiFuzz(browser, baseUrl) {
	const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const page = await context.newPage();
	const uncaught = [];
	page.on("pageerror", (err) => uncaught.push(err.message));

	await page.goto(`${baseUrl}/`, { waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="roam-shell"]');

	let seed = 424242;
	const rand = () => {
		seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
		return seed;
	};
	const selectors = ['a[href="/"]', 'a[href="/fixture/alpha"]', 'a[href="/fixture/beta"]', 'a[href="/unknown/view"]', '[data-testid="trigger-fault-btn"]'];
	const OPS = 40;
	for (let i = 0; i < OPS; i++) {
		const choice = rand() % 7;
		if (choice < 5) {
			await page.click(selectors[choice]);
		} else if (choice === 5) {
			const narrow = rand() % 2 === 0;
			await page.setViewportSize(narrow ? { width: 390, height: 844 } : { width: 1440, height: 900 });
		} else {
			await page.evaluate(() => window.history.back());
		}
		assert.equal(await page.isVisible('[data-testid="roam-shell"]'), true);
		const noOverflow = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
		assert.equal(noOverflow, true, `UI fuzz step ${i}: horizontal overflow`);
	}

	await page.click('a[href="/"]');
	await page.waitForSelector('[data-testid="home-view"]');
	assert.equal(await page.evaluate(() => window.__ROAM_CLIENT__?.activeSubscriptionCount()), 0);
	assert.equal(uncaught.length, 0, `UI fuzz uncaught errors: ${uncaught.join("; ")}`);
	await context.close();
	await waitForServerHolds(baseUrl, 0);
	return { ops: OPS, uncaughtErrors: uncaught.length, finalServerHolds: 0 };
}

async function measureColdBootPerf(browser, baseUrl, runs = 12) {
	const samples = [];
	for (let i = 0; i < runs; i++) {
		const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
		const page = await context.newPage();
		const cdp = await context.newCDPSession(page);
		await cdp.send("Emulation.setCPUThrottlingRate", { rate: 4 });

		await page.goto(`${baseUrl}/fixture/alpha`, { waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="fixture-alpha"]');
		await page.waitForFunction(() => typeof window.__ROAM_BOOT_MS__ === "number");
		const ms = await page.evaluate(() => window.__ROAM_BOOT_MS__);
		samples.push(Number(ms.toFixed(2)));
		await context.close();
	}
	const sorted = [...samples].sort((a, b) => a - b);
	const p50 = sorted[Math.floor(sorted.length * 0.5)];
	const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
	const max = sorted[sorted.length - 1];
	assert.ok(p95 <= 2500, `cold-boot 4x CPU p95 ${p95}ms exceeded 2500ms cap`);
	return { runs, cpuThrottlingRate: 4, capMs: 2500, p50Ms: p50, p95Ms: p95, maxMs: max, samplesMs: samples };
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-web-e2e-"));
const port = await pickFreePort();
const baseUrl = `http://127.0.0.1:${port}`;
const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
	env: {
		...process.env,
		ROAM_WEB_DIST_DIR: DIST_DIR,
		XDG_DATA_HOME: path.join(tmpDir, "data"),
		XDG_STATE_HOME: path.join(tmpDir, "state"),
		XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
	},
	stdio: ["ignore", "pipe", "pipe"],
});

let stderrLog = "";
serverProc.stderr.on("data", (chunk) => {
	stderrLog += chunk.toString();
});

try {
	await waitForHealth(baseUrl);
	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});
	try {
		await verifyViewport(browser, baseUrl, { width: 1440, height: 900 }, "desktop-1440x900");
		await verifyViewport(browser, baseUrl, { width: 390, height: 844 }, "phone-390x844");
		const uiFuzz = await runLiveUiFuzz(browser, baseUrl);
		const perf = await measureColdBootPerf(browser, baseUrl, 12);
		console.log(JSON.stringify({ ok: true, viewports: ["1440x900", "390x844"], uiFuzz, perf }, null, 2));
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
