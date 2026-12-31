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
		body: JSON.stringify({ token, label: "live-harness-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

function startMockStreamingProvider(port) {
	return new Promise((resolve, reject) => {
		const server = http.createServer((req, res) => {
			if (req.method !== "POST" || req.url !== "/stream") {
				res.writeHead(404);
				res.end();
				return;
			}
			req.resume();
			req.on("end", async () => {
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"Cache-Control": "no-cache",
					Connection: "close",
				});
				const writeChunk = (obj) => {
					if (!res.writableEnded) {
						res.write(`data: ${JSON.stringify(obj)}\n\n`);
					}
				};
				writeChunk({ type: "text_delta", text: "Live streamed hello " });
				writeChunk({
					type: "tool_call",
					call_id: "live-call-ext-1",
					tool_name: "pi__things__write_note",
					arguments: { title: "Audit", body: "In-flight note", delayMs: 5000 },
				});
				await delay(300);
				writeChunk({ type: "text_delta", text: "POST_CANCEL_MUST_NOT_APPEAR" });
				writeChunk({ type: "usage", usage: { inputTokens: 20, outputTokens: 10 } });
				writeChunk({ type: "stop", reason: "end_turn" });
				res.end();
			});
		});
		server.on("error", reject);
		server.listen(port, "127.0.0.1", () => resolve(server));
	});
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-harness-e2e-"));
const serverPort = await pickFreePort();
const providerPort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const providerUrl = `http://127.0.0.1:${providerPort}/stream`;

const providerServer = await startMockStreamingProvider(providerPort);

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

		const harnessUrl = `${baseUrl}/harness?sessionId=live-e2e-sess&providerUrl=${encodeURIComponent(providerUrl)}`;
		await page.goto(harnessUrl, { waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="harness-view"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="harness-ws-status"]')?.textContent?.includes("connected"),
			null,
			{ timeout: 5000 },
		);

		// Start a streaming turn that invokes a slow external side-effect tool.
		await page.click('[data-testid="harness-start-btn"]');
		await page.waitForSelector('[data-testid="harness-text-part"]', { timeout: 5000 });
		await page.waitForSelector('[data-testid="harness-tool-call"][data-call-id="live-call-ext-1"]', {
			timeout: 5000,
		});

		// Cancel mid-tool and assert explicit AmbiguousSideEffect terminal result.
		await page.click('[data-testid="harness-cancel-btn"]');
		await page.waitForSelector(
			'[data-testid="harness-tool-result"][data-call-id="live-call-ext-1"][data-outcome-status="ambiguous_side_effect"]',
			{ timeout: 5000 },
		);

		// Wait briefly past the provider's delayed post-cancel chunk to confirm zero post-cancel writes.
		await delay(450);

		// Restart worker -> rotates epoch to 2 and replays deterministically from Durable storage.
		await page.click('[data-testid="harness-restart-worker-btn"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="harness-worker-epoch"]')?.textContent?.includes("Epoch: 2"),
			null,
			{ timeout: 5000 },
		);

		// Full page reload to prove Durable replay survives UI reload.
		await page.reload({ waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="harness-view"]');
		await page.waitForSelector('[data-testid="harness-tool-result"][data-call-id="live-call-ext-1"]', {
			timeout: 5000,
		});

		const resultCount = await page.locator('[data-testid="harness-tool-result"][data-call-id="live-call-ext-1"]').count();
		assert.equal(resultCount, 1, `expected exactly 1 terminal result for live-call-ext-1, got ${resultCount}`);

		const badgeText = await page.textContent(
			'[data-testid="harness-tool-result"][data-call-id="live-call-ext-1"] [data-testid="harness-outcome-badge"]',
		);
		assert.equal(badgeText?.trim(), "AmbiguousSideEffect");

		const transcriptText = (await page.textContent('[data-testid="harness-transcript"]')) ?? "";
		assert.ok(transcriptText.includes("Live streamed hello"), "missing streamed pre-cancel text");
		assert.ok(!transcriptText.includes("POST_CANCEL_MUST_NOT_APPEAR"), "post-cancel write leaked into transcript!");
		assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);

		console.log(
			JSON.stringify(
				{
					ok: true,
					sessionId: "live-e2e-sess",
					workerEpoch: 2,
					terminalResultsForCall: resultCount,
					outcomeBadge: badgeText?.trim(),
					postCancelWriteBlocked: true,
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
