import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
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

function runGit(repoDir, args) {
	execFileSync("git", ["-C", repoDir, ...args], { stdio: "pipe" });
}

function prepareFixtureRepo(repoDir) {
	mkdirSync(repoDir, { recursive: true });
	runGit(repoDir, ["init", "-b", "main"]);
	runGit(repoDir, ["config", "user.email", "reviewer@example.com"]);
	runGit(repoDir, ["config", "user.name", "Reviewer"]);

	writeFileSync(path.join(repoDir, "app.ts"), "export function greet(): string {\n  return 'v1';\n}\n");
	runGit(repoDir, ["add", "app.ts"]);
	runGit(repoDir, ["commit", "-m", "init main"]);

	runGit(repoDir, ["checkout", "-b", "feature/review-stack"]);
	writeFileSync(path.join(repoDir, "app.ts"), "export function greet(): string {\n  return 'v2';\n}\n");
	runGit(repoDir, ["add", "app.ts"]);
	runGit(repoDir, ["commit", "-m", "commit 1: update greet"]);

	writeFileSync(path.join(repoDir, "staged.ts"), "export const stagedFlag = true;\n");
	runGit(repoDir, ["add", "staged.ts"]);

	writeFileSync(path.join(repoDir, "app.ts"), "export function greet(): string {\n  return 'v3-working';\n}\n");

	const bigLines = Array.from({ length: 5000 }, (_, i) => `export const line_${i + 1} = ${i + 1}; // row ${i + 1}`).join("\n");
	writeFileSync(path.join(repoDir, "huge_5000.ts"), `${bigLines}\n`);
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

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-diff-e2e-"));
const repoDir = path.join(tmpDir, "repo");
prepareFixtureRepo(repoDir);

const serverPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	ROAM_GIT_REPO: repoDir,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(serverPort), "--no-open"], {
	env: serverEnv,
	stdio: ["ignore", "pipe", "pipe"],
});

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
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ token: ownerLinkToken, label: "live-diff-e2e", kind: "owner" }),
	});
	const ownerAuth = await redeemRes.json();
	assert.equal(redeemRes.status, 200, `redeem failed: ${JSON.stringify(ownerAuth)}`);
	const ownerToken = ownerAuth.token;

	const unauthRes = await fetch(`${baseUrl}/_ultron-roam/vcs/stack`);
	assert.equal(unauthRes.status, 401, "unauthenticated stack must return 401");

	browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-gpu"],
	});

	const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 } });
	const phonePage = await phoneCtx.newPage();
	const errors = [];
	phonePage.on("pageerror", (err) => errors.push(err.message));

	const changesUrl = `${baseUrl}/changes?token=${encodeURIComponent(ownerToken)}&conversation=conv-live-48&remote=${encodeURIComponent("ssh://dev.internal/srv/repo")}`;
	await phonePage.goto(changesUrl, { waitUntil: "domcontentloaded" });
	await phonePage.waitForSelector('[data-testid="diff-stack-view"]');
	await phonePage.waitForSelector('[data-testid="vcs-file-item"][data-file-path="app.ts"]');

	const overflow = await phonePage.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 2);
	assert.equal(overflow, false, "390px phone viewport must not overflow horizontally");

	await phonePage.click('[data-testid="vcs-rev-staged"]');
	await phonePage.waitForSelector('[data-testid="vcs-file-item"][data-file-path="staged.ts"]');

	await phonePage.click('[data-testid="vcs-rev-working"]');
	await phonePage.waitForSelector('[data-testid="vcs-file-item"][data-file-path="app.ts"]');
	await phonePage.click('[data-testid="vcs-file-item"][data-file-path="app.ts"]');
	await phonePage.waitForSelector('[data-testid="vcs-line-comment-btn"][data-line-number="2"]');

	await phonePage.click('[data-testid="vcs-line-comment-btn"][data-line-number="2"]');
	await phonePage.fill('[data-testid="vcs-comment-input"]', "Verify return value on phone");
	await phonePage.click('[data-testid="vcs-comment-submit"]');
	await phonePage.waitForSelector('[data-testid="vcs-comment-item"][data-anchor-status="current"]');

	writeFileSync(path.join(repoDir, "app.ts"), "export function greet(): string {\n  return 'v4-edited';\n}\n");
	await phonePage.click('[data-testid="vcs-reload-btn"]');
	await phonePage.waitForSelector('[data-testid="vcs-comment-item"][data-anchor-status="outdated"]');

	await phonePage.click('[data-testid="vcs-handoff-btn"]');
	await phonePage.waitForSelector('[data-testid="vcs-handoff-status"]');
	await phonePage.click('[data-testid="vcs-handoff-btn"]');
	await delay(100);

	const delivRes = await fetch(`${baseUrl}/_ultron-roam/vcs/deliveries?conversationId=conv-live-48`, {
		headers: { Authorization: `Bearer ${ownerToken}` },
	});
	assert.equal(delivRes.status, 200);
	const delivJson = await delivRes.json();
	assert.equal(delivJson.deliveries.length, 1, "conversation must receive exactly one idempotent review delivery");
	assert.equal(errors.length, 0, `browser page errors: ${errors.join("; ")}`);
	await phoneCtx.close();

	const benchCtx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const benchPage = await benchCtx.newPage();
	const samplesMs = [];
	for (let i = 0; i < 12; i++) {
		const url = `${baseUrl}/diff?token=${encodeURIComponent(ownerToken)}&rev=working&sample=${i}`;
		await benchPage.goto(url, { waitUntil: "domcontentloaded" });
		await benchPage.waitForSelector('[data-testid="vcs-file-item"][data-file-path="huge_5000.ts"]');
		await benchPage.click('[data-testid="vcs-file-item"][data-file-path="huge_5000.ts"]');
		await benchPage.waitForFunction(() => {
			const vp = document.querySelector('[data-testid="vcs-diff-viewport"]');
			return vp && Number(vp.getAttribute("data-total-rows")) >= 5000 && Number(vp.getAttribute("data-rendered-rows")) > 0;
		});
		const perf = await benchPage.evaluate(() => {
			const vp = document.querySelector('[data-testid="vcs-diff-viewport"]');
			return {
				openDurationMs: window.__ROAM_DIFF_PERF__?.openDurationMs ?? 0,
				totalRows: Number(vp?.getAttribute("data-total-rows") ?? 0),
				renderedRows: Number(vp?.getAttribute("data-rendered-rows") ?? 0),
			};
		});
		assert.ok(perf.totalRows >= 5000, `expected >= 5000 rows, got ${perf.totalRows}`);
		assert.ok(perf.renderedRows <= 45, `expected virtualized DOM rows <= 45, got ${perf.renderedRows}`);
		samplesMs.push(perf.openDurationMs);
	}
	await benchCtx.close();

	samplesMs.sort((a, b) => a - b);
	const p50 = percentile(samplesMs, 50);
	const p95 = percentile(samplesMs, 95);
	console.log(JSON.stringify({ ok: true, samples: samplesMs.length, p50Ms: p50, p95Ms: p95, maxMs: samplesMs[samplesMs.length - 1] }));
	assert.ok(p95 <= 500.0, `5000-line diff open p95 ${p95}ms exceeded 500.0ms budget`);
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	rmSync(tmpDir, { recursive: true, force: true });
}
