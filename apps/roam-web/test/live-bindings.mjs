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
	const base = path.join(os.homedir(), ".local/share/mise/installs/npm-playwright");
	if (existsSync(base)) {
		for (const ver of readdirSync(base).sort().reverse()) {
			const candidate = path.join(base, ver, "lib/node_modules/playwright/index.mjs");
			if (existsSync(candidate)) return candidate;
		}
	}
	throw new Error("Playwright entry not found; set PLAYWRIGHT_ENTRY");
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

async function provisionTwoUsers(baseUrl, serverEnv) {
	const loginOut = execFileSync(SERVER_BIN, ["login", "--link"], {
		env: serverEnv,
		encoding: "utf8",
	});
	const match = loginOut.match(/token=([A-Za-z0-9._~-]+)/);
	assert.ok(match, `expected owner link token in login output, got: ${loginOut}`);
	const ownerLinkToken = match[1];

	const redeemA = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ token: ownerLinkToken, kind: "owner", label: "ProfileA" }),
	});
	assert.equal(redeemA.status, 200, `owner redeem failed: ${await redeemA.clone().text()}`);
	const userA = await redeemA.json();
	assert.ok(userA.token, "User A must receive a bearer token");

	const inviteRes = await fetch(`${baseUrl}/_ultron-roam/invites`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Authorization: `Bearer ${userA.token}` },
		body: JSON.stringify({ grantedScope: "member", maxUses: 1, ttlMs: 60000 }),
	});
	assert.equal(inviteRes.status, 200, `mint invite failed: ${await inviteRes.clone().text()}`);
	const invite = await inviteRes.json();

	const redeemB = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ token: invite.token, kind: "invite", label: "ProfileB", name: "UserB" }),
	});
	assert.equal(redeemB.status, 200, `invite redeem failed: ${await redeemB.clone().text()}`);
	const userB = await redeemB.json();
	assert.ok(userB.token, "User B must receive a bearer token");
	return { tokenA: userA.token, tokenB: userB.token };
}

async function runIsolationE2E(browser, baseUrl, tokenA, tokenB) {
	const ctxA = await browser.newContext({ viewport: { width: 1280, height: 800 } });
	const ctxB = await browser.newContext({ viewport: { width: 1280, height: 800 } });
	const pageA = await ctxA.newPage();
	const pageB = await ctxB.newPage();
	const errors = [];
	pageA.on("pageerror", (e) => errors.push(`A: ${e.message}`));
	pageB.on("pageerror", (e) => errors.push(`B: ${e.message}`));

	await pageA.goto(`${baseUrl}/?ultron-roam-token=${encodeURIComponent(tokenA)}`, { waitUntil: "networkidle" });
	await pageB.goto(`${baseUrl}/?ultron-roam-token=${encodeURIComponent(tokenB)}`, { waitUntil: "networkidle" });
	await pageA.waitForSelector('[data-testid="bindings-bar"]');
	await pageB.waitForSelector('[data-testid="bindings-bar"]');

	assert.equal(pageA.url().includes("ultron-roam-token"), false, "token must be scrubbed from URL");

	await pageA.click('[data-testid="open-settings-btn"]');
	await pageA.waitForSelector('[data-testid="settings-modal"]');
	await pageA.click('[data-testid="settings-tab-keyboard-shortcuts"]');
	await pageA.waitForSelector('[data-testid="record-key-pi.commands.quick-action"]');
	await pageA.click('[data-testid="record-key-pi.commands.quick-action"]');
	await pageA.keyboard.press("Alt+j");
	await pageA.waitForFunction(() =>
		document.querySelector('[data-testid="kbd-pi.commands.quick-action"]')?.textContent?.toLowerCase().includes("j"),
	);
	await pageA.click('[data-testid="settings-close-btn"]');

	await delay(150);

	await pageA.click('[data-testid="composer-input"]');
	await pageA.keyboard.press("Alt+j");
	await delay(50);
	const countInField = await pageA.textContent('[data-testid="action-fire-count"]');
	assert.equal(countInField?.trim(), "Actions: 0", "shortcut must NOT fire while composer input is focused");

	await pageA.reload({ waitUntil: "networkidle" });
	await pageB.reload({ waitUntil: "networkidle" });
	await pageA.waitForSelector('[data-testid="bindings-bar"]');
	await pageB.waitForSelector('[data-testid="bindings-bar"]');
	await pageA.waitForFunction(() => {
		const res = window.__ROAM_COMMANDS__?.getResolved();
		const qa = res?.bindings.find((b) => b.commandId === "pi.commands.quick-action");
		return qa?.chords.includes("alt+j");
	});

	await pageA.click('[data-testid="roam-shell"]');
	await pageA.keyboard.press("Alt+j");
	await pageB.click('[data-testid="roam-shell"]');
	await pageB.keyboard.press("Alt+j");
	await delay(50);

	const logA = await pageA.evaluate(() => window.__ROAM_ACTION_LOG__ ?? []);
	const logB = await pageB.evaluate(() => window.__ROAM_ACTION_LOG__ ?? []);
	assert.deepEqual(logA, ["pi.commands.quick-action"], "User A remapped action must fire exactly once after reload");
	assert.deepEqual(logB, [], "User B must NOT inherit User A's remapped shortcut");
	assert.equal(errors.length, 0, `unexpected page errors: ${errors.join("; ")}`);

	await ctxA.close();
	await ctxB.close();
}

async function runPalette500PerfBenchmark(browser, baseUrl, samplesCount = 55) {
	const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
	const page = await ctx.newPage();
	await page.goto(`${baseUrl}/`, { waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="bindings-bar"]');

	const totalCommands = await page.evaluate(() => {
		const reg = window.__ROAM_COMMANDS__;
		const extra = [];
		for (let i = 0; i < 500; i++) {
			extra.push({
				id: `bench.cmd.${String(i).padStart(3, "0")}`,
				title: `Benchmark Command ${i} — Action`,
				category: i % 2 === 0 ? "BenchA" : "BenchB",
				scope: "global",
				defaultChords: [],
				run: () => {},
			});
		}
		reg.registerMany(extra);
		return reg.list().length;
	});
	assert.ok(totalCommands >= 500, `expected >= 500 commands, got ${totalCommands}`);

	const samplesMs = [];
	for (let i = 0; i < samplesCount; i++) {
		await page.evaluate(() => {
			performance.clearMarks("roam:palette:keydown");
			performance.clearMarks("roam:palette:populated");
			performance.clearMeasures("roam:palette:open");
		});
		await page.keyboard.press("Control+k");
		await page.waitForSelector('[data-testid="command-palette"]');
		const duration = await page.evaluate(() => {
			const entries = performance.getEntriesByName("roam:palette:open");
			return entries.length > 0 ? entries[entries.length - 1].duration : -1;
		});
		assert.ok(duration >= 0, "palette perf measure must be recorded");
		samplesMs.push(Number(duration.toFixed(2)));
		await page.keyboard.press("Escape");
		await page.waitForSelector('[data-testid="command-palette"]', { state: "detached" });
	}

	const sorted = [...samplesMs].sort((a, b) => a - b);
	const p50Ms = sorted[Math.floor(sorted.length * 0.5)];
	const p95Ms = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
	const maxMs = sorted[sorted.length - 1];
	assert.ok(p95Ms <= 100.0, `500-command palette keydown->populated p95 ${p95Ms}ms exceeded 100.0ms cap`);

	await ctx.close();
	return { totalCommands, samples: samplesCount, capMs: 100.0, p50Ms, p95Ms, maxMs };
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-bindings-e2e-"));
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
	const { tokenA, tokenB } = await provisionTwoUsers(baseUrl, serverEnv);
	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});
	try {
		await runIsolationE2E(browser, baseUrl, tokenA, tokenB);
		const perf = await runPalette500PerfBenchmark(browser, baseUrl, 55);
		console.log(JSON.stringify({ ok: true, e2eIsolation: "passed", palettePerf500: perf }, null, 2));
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
