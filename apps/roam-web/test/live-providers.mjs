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
		headers: {
			"Content-Type": "application/json",
			Origin: baseUrl,
		},
		body: JSON.stringify({ token, label: "live-providers-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

function startRecordingMockProvider(port, recordedRequests) {
	return new Promise((resolve, reject) => {
		const server = http.createServer((req, res) => {
			if (req.method !== "POST" || req.url !== "/stream") {
				res.writeHead(404);
				res.end();
				return;
			}
			const chunks = [];
			req.on("data", (c) => chunks.push(c));
			req.on("end", () => {
				const raw = Buffer.concat(chunks).toString("utf8");
				const parsed = JSON.parse(raw);
				recordedRequests.push({
					model: parsed.model,
					prompt: parsed.prompt,
				});
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"Cache-Control": "no-cache",
					Connection: "close",
				});
				const writeChunk = (obj) => {
					res.write(`data: ${JSON.stringify(obj)}

`);
				};
				writeChunk({ type: "text_delta", text: `reply from ${parsed.model}` });
				writeChunk({ type: "usage", usage: { inputTokens: 25, outputTokens: 12 } });
				writeChunk({ type: "stop", reason: "end_turn" });
				res.end();
			});
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.ceil((p / 100) * sorted.length) - 1);
	return sorted[idx];
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-providers-e2e-"));
const serverPort = await pickFreePort();
const providerPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const providerUrl = `http://127.0.0.1:${providerPort}/stream`;
const recordedRequests = [];

const providerServer = await startRecordingMockProvider(providerPort, recordedRequests);

const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(serverPort), "--no-open"], {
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
		const ctx = await browser.newContext({ viewport: { width: 1280, height: 860 } });
		const page = await ctx.newPage();
		const pageErrors = [];
		page.on("pageerror", (err) => pageErrors.push(err.message));

		await page.addInitScript((tok) => {
			window.__ROAM_BEARER_TOKEN__ = tok;
			window.sessionStorage.setItem("roam.bearer.token", tok);
		}, ownerToken);

		await page.goto(`${baseUrl}/providers`, { waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="providers-view"]');
		await page.waitForSelector('[data-testid="provider-model-row"][data-model-id="fixture-model-a"]');

		const secretSentinel = "sk-live-chromium-secret-0001";
		await page.fill('[data-testid="provider-secret-input"]', secretSentinel);
		await page.fill('[data-testid="provider-endpoint-input"]', providerUrl);
		await page.click('[data-testid="provider-add-account-btn"]');
		await page.waitForSelector('[data-testid="provider-account-row"][data-account-id="local-stream"][data-account-status="active"]');

		const domText = await page.evaluate(() => document.body.innerText);
		assert.ok(!domText.includes(secretSentinel), "raw API key leaked into DOM!");

		await page.click('[data-testid="provider-select-model-fixture-model-a"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="provider-active-selection"]')?.textContent?.includes("fixture-model-a"),
			null,
			{ timeout: 5000 },
		);
		await page.click('[data-testid="provider-run-turn-btn"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="provider-turn-result"]')?.textContent?.includes("fixture-model-a"),
			null,
			{ timeout: 5000 },
		);

		await page.click('[data-testid="provider-select-model-fixture-model-b"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="provider-active-selection"]')?.textContent?.includes("fixture-model-b"),
			null,
			{ timeout: 5000 },
		);
		await page.click('[data-testid="provider-run-turn-btn"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="provider-turn-result"]')?.textContent?.includes("fixture-model-b"),
			null,
			{ timeout: 5000 },
		);

		await page.click('[data-testid="provider-revoke-btn-local-stream"]');
		await page.waitForSelector('[data-testid="provider-account-row"][data-account-id="local-stream"][data-account-status="revoked"]');
		await page.click('[data-testid="provider-run-turn-btn"]');
		await page.waitForSelector('[data-testid="provider-picker-error"]', { timeout: 5000 });
		const errText = (await page.textContent('[data-testid="provider-picker-error"]')) ?? "";
		assert.ok(
			errText.includes("provider_account_revoked"),
			`expected provider_account_revoked error, got: ${errText}`,
		);

		const recordedModels = recordedRequests.map((r) => r.model);
		assert.deepEqual(
			recordedModels,
			["fixture-model-a", "fixture-model-b"],
			`expected exactly two turns [fixture-model-a, fixture-model-b] and ZERO after revoke, got: ${JSON.stringify(recordedModels)}`,
		);

		await page.click('[data-testid="provider-load-1000-btn"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="provider-model-count"]')?.textContent?.includes("total loaded: 1017"),
			null,
			{ timeout: 5000 },
		);

		const queries = [
			"anthropic",
			"openai",
			"gemini",
			"mistral",
			"bedrock",
			"bench-0",
			"0042",
			"0500",
			"0999",
			"vertex",
			"codex",
			"claude",
			"antigravity",
			"pi-messages",
			"fixture",
			"",
			"0123",
			"0456",
			"0789",
			"compatible",
			"responses",
			"completions",
			"0001",
			"0888",
			"0333",
		];

		const samplesMs = [];
		for (const q of queries) {
			const elapsed = await page.evaluate(async (queryText) => {
				const input = document.querySelector('[data-testid="provider-model-search"]');
				if (!(input instanceof HTMLInputElement)) throw new Error("search input missing");
				const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
				const t0 = performance.now();
				setter?.call(input, queryText);
				input.dispatchEvent(new Event("input", { bubbles: true }));
				await new Promise((r) => {
					requestAnimationFrame(() => {
						requestAnimationFrame(() => r(undefined));
					});
				});
				return performance.now() - t0;
			}, q);
			samplesMs.push(elapsed);
		}
		samplesMs.sort((a, b) => a - b);
		const p50 = Number(percentile(samplesMs, 50).toFixed(2));
		const p95 = Number(percentile(samplesMs, 95).toFixed(2));
		assert.ok(p95 <= 250.0, `1000-entry picker p95 ${p95} ms exceeded 250.0 ms cap`);
		assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);

		console.log(
			JSON.stringify(
				{
					ok: true,
					recordedModels,
					requestsAfterRevoke: recordedRequests.length - 2,
					revokeError: errText.trim(),
					rawSecretLeaked: false,
					pickerBenchEntries: 1017,
					pickerBenchSamples: samplesMs.length,
					pickerP50Ms: p50,
					pickerP95Ms: p95,
				},
				null,
				2,
			),
		);
		await ctx.close();
	} finally {
		await browser.close();
	}
} finally {
	providerServer.close();
	serverProc.kill("SIGTERM");
	await new Promise((resolve) => {
		serverProc.once("exit", () => resolve(undefined));
	});
	rmSync(tmpDir, { recursive: true, force: true });
	if (stderrLog.trim()) console.error("server stderr:", stderrLog.trim());
}
