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

async function waitForText(page, predicateText, timeout = 5000) {
	await page.waitForFunction(
		(needle) => (document.querySelector('[data-testid="markdown-editor"]')?.value ?? "").includes(needle),
		predicateText,
		{ timeout },
	);
}

async function waitForEqualText(pageA, pageB, maxAttempts = 160) {
	for (let attempt = 0; attempt < maxAttempts; attempt++) {
		const [a, b] = await Promise.all([
			pageA.inputValue('[data-testid="markdown-editor"]'),
			pageB.inputValue('[data-testid="markdown-editor"]'),
		]);
		if (a === b) return a;
		await delay(30);
	}
	const [a, b] = await Promise.all([
		pageA.inputValue('[data-testid="markdown-editor"]'),
		pageB.inputValue('[data-testid="markdown-editor"]'),
	]);
	assert.equal(a, b, "tabs failed to converge");
	return a;
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-markdown-e2e-"));
const serverPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;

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
		body: JSON.stringify({ token: linkToken, label: "pr50-e2e" }),
	});
	assert.equal(redeemRes.status, 200);
	const { token: ownerToken } = await redeemRes.json();

	browser = await chromium.launch({ executablePath: CHROMIUM_EXEC, headless: true });
	const ctx = await browser.newContext({ viewport: { width: 390, height: 844 } });
	const pageA = await ctx.newPage();
	const pageB = await ctx.newPage();
	const pageErrors = [];
	pageA.on("pageerror", (e) => pageErrors.push(`A:${e.message}`));
	pageB.on("pageerror", (e) => pageErrors.push(`B:${e.message}`));

	for (const p of [pageA, pageB]) {
		await p.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });
		await p.evaluate((tok) => window.sessionStorage.setItem("roam.bearer.token", tok), ownerToken);
	}

	await pageA.goto(`${baseUrl}/markdown?doc=pr50-live&client=alice`, { waitUntil: "domcontentloaded" });
	await pageB.goto(`${baseUrl}/markdown?doc=pr50-live&client=bob`, { waitUntil: "domcontentloaded" });
	await Promise.all([
		pageA.waitForSelector('[data-testid="markdown-doc-view"]'),
		pageB.waitForSelector('[data-testid="markdown-doc-view"]'),
	]);

	const mobileOverflow = await pageA.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 2);
	assert.equal(mobileOverflow, false, "390px mobile viewport must not overflow horizontally");

	const initialText = await pageA.inputValue('[data-testid="markdown-editor"]');
	await Promise.all([
		pageA.fill('[data-testid="markdown-editor"]', `${initialText}\nAlice paragraph edit.`),
		pageB.fill('[data-testid="markdown-editor"]', `Bob header edit.\n${initialText}`),
	]);

	await waitForText(pageA, "Bob header edit.");
	await waitForText(pageB, "Alice paragraph edit.");
	const converged = await waitForEqualText(pageA, pageB);
	assert.ok(converged.includes("Alice paragraph edit."), "Alice edit preserved");
	assert.ok(converged.includes("Bob header edit."), "Bob edit preserved");

	await pageA.fill('[data-testid="comment-input"]', "Review this paragraph");
	await pageA.click('[data-testid="add-comment-btn"]');
	await pageA.waitForSelector('[data-testid^="handoff-comment-"]');
	await pageB.waitForSelector('[data-testid^="handoff-comment-"]');

	const handoffBtn = pageA.locator('[data-testid^="handoff-comment-"]').first();
	await handoffBtn.click();
	await handoffBtn.click();
	await pageB.waitForFunction(
		() => document.querySelector('[data-testid="markdown-handoff-list"]')?.getAttribute("data-handoff-count") === "1",
		null,
		{ timeout: 5000 },
	);
	const countA = await pageA.getAttribute('[data-testid="markdown-handoff-list"]', "data-handoff-count");
	const countB = await pageB.getAttribute('[data-testid="markdown-handoff-list"]', "data-handoff-count");
	assert.equal(countA, "1", "exactly one linked handoff message on tab A");
	assert.equal(countB, "1", "exactly one linked handoff message on tab B");

	await pageA.click('[data-testid="markdown-toggle-online-btn"]');
	const textBeforeOffline = await pageA.inputValue('[data-testid="markdown-editor"]');
	await pageA.fill('[data-testid="markdown-editor"]', `${textBeforeOffline}\nOffline-A`);
	const textB = await pageB.inputValue('[data-testid="markdown-editor"]');
	await pageB.fill('[data-testid="markdown-editor"]', `${textB}\nOnline-B`);
	await pageA.click('[data-testid="markdown-toggle-online-btn"]');

	await waitForText(pageA, "Online-B");
	await waitForText(pageB, "Offline-A");
	await waitForEqualText(pageA, pageB);

	await pageA.click('[data-testid="markdown-history-btn"]');
	await pageA.waitForSelector('[data-testid="markdown-history-drawer"]');
	const revsBeforeRestore = await pageA.evaluate(() => window.__roamMarkdownDebug?.getRevisionCount() ?? 0);
	await pageA.click('[data-testid="restore-rev-1"]');
	const restoredText = await waitForEqualText(pageA, pageB);
	assert.equal(restoredText, initialText, "both tabs must converge on restored r1 text");
	const revsAfterRestore = await pageA.evaluate(() => window.__roamMarkdownDebug?.getRevisionCount() ?? 0);
	assert.ok(revsAfterRestore > revsBeforeRestore, "restore must append monotonic revision");

	const xssPayload = `${initialText}\n[bad](javascript:alert(1))\n<script>window.__xss=1</script>\n[good](https://example.com)`;
	await pageA.fill('[data-testid="markdown-editor"]', xssPayload);
	await waitForText(pageB, "https://example.com");
	const xssCheck = await pageB.evaluate(() => ({
		scripts: document.querySelectorAll('[data-testid="markdown-preview"] script').length,
		jsLinks: document.querySelectorAll('[data-testid="markdown-preview"] a[href^="javascript:"]').length,
		safeLinks: document.querySelectorAll('[data-testid="markdown-preview"] a[href="https://example.com"]').length,
		xssGlobal: window.__xss ?? null,
	}));
	assert.equal(xssCheck.scripts, 0, "preview must contain zero script elements");
	assert.equal(xssCheck.jsLinks, 0, "preview must contain zero javascript: links");
	assert.equal(xssCheck.safeLinks, 1, "preview must keep safe https link");
	assert.equal(xssCheck.xssGlobal, null, "XSS payload must never execute");

	const perfA = await ctx.newPage();
	const perfB = await ctx.newPage();
	await perfA.goto(`${baseUrl}/markdown?doc=pr50-perf&client=perf-a`, { waitUntil: "domcontentloaded" });
	await perfB.goto(`${baseUrl}/markdown?doc=pr50-perf&client=perf-b`, { waitUntil: "domcontentloaded" });
	await Promise.all([
		perfA.waitForSelector('[data-testid="markdown-doc-view"]'),
		perfB.waitForSelector('[data-testid="markdown-doc-view"]'),
	]);

	const line = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. Articulated CRDT line.\n";
	const bigDoc = line.repeat(Math.ceil((100 * 1024) / line.length));
	assert.ok(bigDoc.length >= 100 * 1024, "benchmark doc must be >= 100 KiB");

	await perfA.evaluate((text) => window.__roamMarkdownDebug?.setDocumentText(text), bigDoc);
	await perfB.waitForFunction((minLen) => (window.__roamMarkdownDebug?.getText().length ?? 0) >= minLen, bigDoc.length, {
		timeout: 10000,
	});
	await perfB.evaluate(
		() =>
			new Promise((resolve) => {
				requestAnimationFrame(() => {
					requestAnimationFrame(() => {
						if (window.__roamMarkdownPerf) window.__roamMarkdownPerf.remotePaintLatenciesMs = [];
						resolve();
					});
				});
			}),
	);

	const SAMPLES = 25;
	for (let i = 0; i < SAMPLES; i++) {
		const marker = `tick-${i}`;
		await perfA.evaluate((m) => {
			const cur = window.__roamMarkdownDebug?.getText() ?? "";
			window.__roamMarkdownDebug?.setDocumentText(`${cur}${m}\n`);
		}, marker);
		await perfB.waitForFunction(
			(expectedCount) => (window.__roamMarkdownPerf?.remotePaintLatenciesMs.length ?? 0) >= expectedCount,
			i + 1,
			{ timeout: 5000 },
		);
	}

	const latencies = await perfB.evaluate(() => [...(window.__roamMarkdownPerf?.remotePaintLatenciesMs ?? [])]);
	latencies.sort((a, b) => a - b);
	const p50 = percentile(latencies, 50);
	const p95 = percentile(latencies, 95);
	assert.equal(latencies.length, SAMPLES, `expected ${SAMPLES} perf samples`);
	assert.ok(p95 <= 150.0, `100 KiB edit-to-remote-paint p95 ${p95}ms exceeded 150.0ms cap`);
	assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join("; ")}`);

	console.log(
		JSON.stringify({
			ok: true,
			docBytes: bigDoc.length,
			samples: SAMPLES,
			p50Ms: p50,
			p95Ms: p95,
			handoffCount: Number(countB),
			revsAfterRestore,
		}),
	);
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	rmSync(tmpDir, { recursive: true, force: true });
}
