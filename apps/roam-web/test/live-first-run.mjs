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
			srv.close(() => {
				resolve(port);
			});
		});
	});
}

async function waitForHealth(baseUrl, maxAttempts = 150) {
	let lastErr = "no response";
	for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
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
			if (req.method !== "POST") {
				res.writeHead(405).end();
				return;
			}
			let raw = "";
			req.on("data", (chunk) => {
				raw += chunk;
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
					Connection: "keep-alive",
				});
				res.write(`data: ${JSON.stringify({ type: "text_delta", text: `Streamed reply for: ${prompt}` })}

`);
				res.write(`data: ${JSON.stringify({ type: "usage", usage: { inputTokens: 10, outputTokens: 8 } })}

`);
				res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}

`);
				res.end();
			});
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

function extractTokenFromUrl(url) {
	const idx = url.indexOf("#token=");
	assert.ok(idx !== -1, `missing #token= in ${url}`);
	return url.slice(idx + "#token=".length).trim();
}

async function redeemToken(baseUrl, token, extra = {}) {
	const res = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Origin: baseUrl },
		body: JSON.stringify({ token, label: "live-first-run-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

async function stopProc(proc) {
	if (!proc || proc.exitCode !== null) return;
	proc.kill("SIGTERM");
	for (let i = 0; i < 40; i += 1) {
		if (proc.exitCode !== null) return;
		await delay(50);
	}
	proc.kill("SIGKILL");
}

function percentile(sortedValues, p) {
	const idx = Math.min(sortedValues.length - 1, Math.max(0, Math.ceil((p / 100) * sortedValues.length) - 1));
	return sortedValues[idx];
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-first-run-e2e-"));
const instanceDir = path.join(tmpDir, "instance");
const serverPort = await pickFreePort();
const providerPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const providerUrl = `http://127.0.0.1:${providerPort}/stream`;

const providerServer = await startMockSseProvider(providerPort);
const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
};
const serverProc = spawn(
	SERVER_BIN,
	["server", "--dir", instanceDir, "--host", "127.0.0.1", "--port", String(serverPort), "--no-open"],
	{ env: serverEnv, stdio: ["ignore", "pipe", "pipe"] },
);

let browser;
const pageErrors = [];

try {
	await waitForHealth(baseUrl);
	const loginJson = JSON.parse(
		execFileSync(SERVER_BIN, ["login", "--link", "--dir", instanceDir, "--json"], {
			env: serverEnv,
			encoding: "utf8",
		}),
	);
	const ownerLinkToken = extractTokenFromUrl(loginJson.url);
	const ownerAuth = await redeemToken(baseUrl, ownerLinkToken, { kind: "owner" });
	const ownerToken = ownerAuth.token;

	browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-gpu"],
	});

	const ownerCtx = await browser.newContext({ viewport: { width: 390, height: 844 } });
	const ownerPage = await ownerCtx.newPage();
	ownerPage.on("pageerror", (err) => pageErrors.push(`owner: ${err.message}`));
	await ownerPage.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, ownerToken);

	const startUrl = `${baseUrl}/?providerUrl=${encodeURIComponent(providerUrl)}`;
	await ownerPage.goto(startUrl, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="home-view"]');
	await ownerPage.waitForSelector('[data-testid="onboarding-welcome-step"]');

	const overflowStart = await ownerPage.evaluate(
		() => document.documentElement.scrollWidth - document.documentElement.clientWidth,
	);
	assert.ok(overflowStart <= 1, `phone viewport horizontal overflow on welcome: ${overflowStart}px`);

	await ownerPage.click('[data-testid="onboarding-start-btn"]');
	await ownerPage.waitForSelector('[data-testid="zero-provider-notice"]');
	await ownerPage.waitForSelector('[data-testid="onboarding-global-settings-panel"]');
	await ownerPage.click('[data-testid="onboarding-save-provider-btn"]');
	await ownerPage.waitForSelector('[data-testid="onboarding-project-step"]');

	await ownerPage.reload({ waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="onboarding-project-step"]');

	await ownerPage.fill('[data-testid="onboarding-project-name"]', "Phone Starter");
	await ownerPage.click('[data-testid="onboarding-create-project-btn"]');
	await ownerPage.waitForSelector('[data-testid="onboarding-session-step"]');

	await ownerPage.fill('[data-testid="onboarding-first-prompt"]', "hello from phone first run");
	await ownerPage.click('[data-testid="onboarding-send-message-btn"]');
	await ownerPage.waitForSelector('[data-testid="onboarding-complete-step"]', { timeout: 15000 });
	const replyText = (await ownerPage.textContent('[data-testid="onboarding-reply-text"]')) ?? "";
	assert.ok(
		replyText.includes("Streamed reply for: hello from phone first run"),
		`expected streamed reply, got: ${replyText}`,
	);

	const thingsSnap = await (
		await fetch(`${baseUrl}/_ultron-roam/things-admin/snapshot`, {
			headers: { Authorization: `Bearer ${ownerToken}` },
		})
	).json();
	const projects = thingsSnap.objects.filter((o) => !o.archived && o.kind === "project");
	assert.equal(projects.length, 1, `expected exactly 1 project, got ${projects.length}`);

	const sessionsJson = await (
		await fetch(`${baseUrl}/_ultron-roam/sessions`, {
			headers: { Authorization: `Bearer ${ownerToken}` },
		})
	).json();
	assert.equal(sessionsJson.sessions.length, 1, `expected exactly 1 session, got ${sessionsJson.sessions.length}`);

	await ownerPage.goto(`${baseUrl}/share/root-workspace`, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="share-admin-controls"]');
	await ownerPage.click('[data-testid="mint-invite-btn"]');
	await ownerPage.waitForSelector('[data-testid="invite-url-output"]');
	const inviteUrl = await ownerPage.inputValue('[data-testid="invite-url-output"]');
	const inviteToken = extractTokenFromUrl(inviteUrl);
	const inviteeAuth = await redeemToken(baseUrl, inviteToken, { name: "Invitee Phone" });

	const inviteeCtx = await browser.newContext({ viewport: { width: 390, height: 844 } });
	const inviteePage = await inviteeCtx.newPage();
	inviteePage.on("pageerror", (err) => pageErrors.push(`invitee: ${err.message}`));
	await inviteePage.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, inviteeAuth.token);

	await inviteePage.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });
	await inviteePage.waitForSelector('[data-testid="invitee-home-view"]');
	assert.equal(await inviteePage.locator('[data-testid="first-run-view"]').count(), 0);

	await inviteePage.goto(`${baseUrl}/onboarding`, { waitUntil: "domcontentloaded" });
	await inviteePage.waitForSelector('[data-testid="invitee-home-view"]');
	assert.equal(await inviteePage.locator('[data-testid="first-run-view"]').count(), 0);
	await inviteeCtx.close();

	const samples = [];
	for (let run = 0; run < 7; run += 1) {
		await ownerPage.goto(`${baseUrl}/?apps=40&run=${run}`, { waitUntil: "domcontentloaded" });
		await ownerPage.waitForFunction(
			() =>
				document.querySelectorAll('[data-testid^="home-app-tile-"]').length >= 40 &&
				typeof window.__ROAM_HOME_RENDER_MS__ === "number",
			null,
			{ timeout: 10000 },
		);
		const ms = await ownerPage.evaluate(() => window.__ROAM_HOME_RENDER_MS__);
		samples.push(Number(ms));
	}
	const sorted = [...samples].sort((a, b) => a - b);
	const p50 = percentile(sorted, 50);
	const p95 = percentile(sorted, 95);
	assert.ok(p95 <= 1200.0, `Home 40-app render p95 ${p95.toFixed(1)} ms exceeded 1200.0 ms`);
	assert.deepEqual(pageErrors, [], `Unexpected page errors: ${pageErrors.join("; ")}`);

	console.log(
		`PASS live-first-run: phone walkthrough + mid-tour reload + 1 project/1 session + invitee bypass + 40-app Home perf p50=${p50.toFixed(1)}ms p95=${p95.toFixed(1)}ms`,
	);
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	providerServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
}
