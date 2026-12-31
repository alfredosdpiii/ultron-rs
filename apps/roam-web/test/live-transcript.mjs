import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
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
			req.on("end", async () => {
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
				if (prompt.includes("SLOW_STOP_TURN")) {
					for (let i = 1; i <= 40; i++) {
						if (res.writableEnded || res.destroyed) break;
						res.write(`data: ${JSON.stringify({ type: "text_delta", text: `slow-${i} ` })}\n\n`);
						await delay(60);
					}
					if (!res.writableEnded) {
						res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}\n\n`);
						res.end();
					}
					return;
				}
				if (prompt.includes("SEED_SHORT")) {
					res.write(`data: ${JSON.stringify({ type: "text_delta", text: `Seed reply for ${prompt}` })}\n\n`);
					res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}\n\n`);
					res.end();
					return;
				}
				const chunks = [
					"## Streaming Reply\n\n",
					"Chunk-1 ",
					"Chunk-2 ",
					"Chunk-3 ",
					"Chunk-4 ",
					"Chunk-5 ",
					"Chunk-6 ",
					"Chunk-7 ",
					"Chunk-8 ",
					"\n```ts\nconst ok = true;\n```\n",
					"DONE_MARKER",
				];
				for (const text of chunks) {
					if (res.writableEnded || res.destroyed) break;
					res.write(`data: ${JSON.stringify({ type: "text_delta", text })}\n\n`);
					await delay(120);
				}
				if (!res.writableEnded) {
					res.write(`data: ${JSON.stringify({ type: "usage", usage: { inputTokens: 42, outputTokens: 19 } })}\n\n`);
					res.write(`data: ${JSON.stringify({ type: "stop", reason: "end_turn" })}\n\n`);
					res.end();
				}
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

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-transcript-e2e-"));
const samplePng = path.join(tmpDir, "sample.png");
writeFileSync(samplePng, Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13]));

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
		body: JSON.stringify({ token: linkToken, label: "pr37-e2e" }),
	});
	assert.equal(redeemRes.status, 200);
	const { token: ownerToken } = await redeemRes.json();

	const createRes = await fetch(`${baseUrl}/_ultron-roam/sessions`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
		body: JSON.stringify({ name: "PR-37 Stream Session", folderPath: ".", model: "roam-pro" }),
	});
	assert.equal(createRes.status, 201);
	const { session } = await createRes.json();

	for (let i = 1; i <= 6; i++) {
		const res = await fetch(`${baseUrl}/_ultron-roam/sessions/${session.id}/submit`, {
			method: "POST",
			headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
			body: JSON.stringify({ prompt: `SEED_SHORT #${i}`, providerUrl }),
		});
		assert.equal(res.status, 200);
	}

	browser = await chromium.launch({ executablePath: CHROMIUM_EXEC, headless: true });
	const ctxA = await browser.newContext();
	const ctxB = await browser.newContext();
	const ctxViewer = await browser.newContext();
	const pageA = await ctxA.newPage();
	const pageB = await ctxB.newPage();
	const viewerPage = await ctxViewer.newPage();

	const pageErrors = [];
	for (const p of [pageA, pageB, viewerPage]) {
		p.on("pageerror", (err) => pageErrors.push(err.message));
	}

	const transcriptUrl = `${baseUrl}/transcript?session=${encodeURIComponent(session.id)}&providerUrl=${encodeURIComponent(providerUrl)}&role=owner`;
	const viewerUrl = `${baseUrl}/transcript?session=${encodeURIComponent(session.id)}&role=viewer`;

	await setPageToken(pageA, baseUrl, ownerToken);
	await setPageToken(pageB, baseUrl, ownerToken);
	await setPageToken(viewerPage, baseUrl, ownerToken);

	await pageA.goto(transcriptUrl, { waitUntil: "domcontentloaded" });
	await pageB.goto(transcriptUrl, { waitUntil: "domcontentloaded" });

	await pageA.waitForFunction(() => document.querySelector('[data-testid="transcript-ws-status"]')?.textContent === "connected");
	await pageB.waitForFunction(() => document.querySelector('[data-testid="transcript-ws-status"]')?.textContent === "connected");
	await pageA.waitForFunction(() => document.querySelectorAll('[data-testid^="transcript-entry-"]').length >= 4);

	const anchorTop = await pageA.evaluate(() => {
		const el = document.querySelector('[data-testid="transcript-scroll-container"]');
		el.scrollTop = 44;
		el.dispatchEvent(new Event("scroll"));
		return el.scrollTop;
	});
	await pageA.waitForFunction(() => document.querySelector('[data-testid="transcript-pinned-state"]')?.textContent === "anchored");

	await pageB.setInputFiles('[data-testid="composer-file-input"]', samplePng);
	await pageB.waitForSelector('[data-testid="composer-attachment-sample.png"]');
	await pageB.fill('[data-testid="composer-textarea"]', "Stream dual browser fixture");
	await pageB.click('[data-testid="composer-send-btn"]');

	await pageB.waitForFunction(
		() => document.querySelector('[data-testid="active-stream-text"]')?.textContent?.includes("Chunk-2"),
		null,
		{ timeout: 6000 },
	).catch(async (err) => {
		const snap = await pageB.evaluate(() => ({
			ws: document.querySelector('[data-testid="transcript-ws-status"]')?.textContent,
			err: document.querySelector('[data-testid="composer-error-banner"]')?.textContent,
			status: document.querySelector('[data-testid="transcript-status-msg"]')?.textContent,
			active: document.querySelector('[data-testid="active-stream-text"]')?.textContent,
			body: document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent?.slice(-300),
		}));
		throw new Error(`${err.message} | pageB snap=${JSON.stringify(snap)}`);
	});
	await pageB.click('[data-testid="transcript-disconnect-btn"]');
	await pageB.waitForFunction(() => document.querySelector('[data-testid="transcript-ws-status"]')?.textContent === "closed");

	await pageA.waitForFunction(() =>
		document.querySelector('[data-testid="active-stream-text"]')?.textContent?.includes("Chunk-5"),
	);

	await pageB.click('[data-testid="transcript-reconnect-btn"]');
	await pageA.waitForFunction(
		() => document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent?.includes("DONE_MARKER"),
		null,
		{ timeout: 10000 },
	);
	await pageB.waitForFunction(
		() => document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent?.includes("DONE_MARKER"),
		null,
		{ timeout: 10000 },
	);
	await pageA.waitForFunction(() => !document.querySelector('[data-testid="active-stream-card"]'), null, { timeout: 10000 });
	await pageB.waitForFunction(() => !document.querySelector('[data-testid="active-stream-card"]'), null, { timeout: 10000 });

	const pageAScrollAfterStream = await pageA.evaluate(
		() => document.querySelector('[data-testid="transcript-scroll-container"]').scrollTop,
	);
	assert.ok(
		Math.abs(pageAScrollAfterStream - anchorTop) <= 8,
		`Page A jumped while streaming: expected ~${anchorTop}, got ${pageAScrollAfterStream}`,
	);

	const sessionStateRes = await fetch(`${baseUrl}/_ultron-roam/sessions/${session.id}`, {
		headers: { Authorization: `Bearer ${ownerToken}` },
	});
	const sessionData = await sessionStateRes.json();
	const committedText = sessionData.recentHistory.entries.filter((e) => e.role === "assistant").at(-1)?.content ?? "";
	assert.equal(committedText.split("Chunk-3").length - 1, 1, "Chunk-3 must appear exactly once");
	assert.ok(committedText.includes("DONE_MARKER"));

	await pageA.click('[data-testid="jump-to-bottom-btn"]');
	await pageA.waitForFunction(
		() => document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent?.includes("DONE_MARKER"),
		null,
		{ timeout: 5000 },
	);
	const [pageALastText, pageBLastText] = await Promise.all([
		pageA.evaluate(() => document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent ?? ""),
		pageB.evaluate(() => document.querySelector('[data-testid="transcript-scroll-container"]')?.textContent ?? ""),
	]);
	assert.ok(pageALastText.includes("DONE_MARKER"));
	assert.ok(pageBLastText.includes("DONE_MARKER"));
	assert.equal(pageBLastText.split("Chunk-3").length - 1, 1, "Page B must have zero duplicate Chunk-3 after reconnect");

	await pageB.fill('[data-testid="composer-textarea"]', "SLOW_STOP_TURN");
	await pageB.click('[data-testid="composer-send-btn"]');
	await pageB.waitForSelector('[data-testid="composer-stop-btn"]', { timeout: 5000 });
	await pageB.click('[data-testid="composer-stop-btn"]');
	await pageB.waitForFunction(() => !document.querySelector('[data-testid="composer-stop-btn"]'), null, { timeout: 5000 });

	await pageA.click('[data-testid="session-info-toggle"]');
	await pageA.waitForSelector('[data-testid="session-info-debug-sections"]');
	const ownerInfoText = await pageA.textContent('[data-testid="session-info-panel"]');
	assert.ok(ownerInfoText?.includes("[REDACTED]"), "Owner debug panel must redact secrets");
	assert.equal(ownerInfoText?.includes("sk-live-secret-token-1234567890"), false);
	assert.equal(ownerInfoText?.includes("sk-proj-sensitive-9988776655"), false);

	await viewerPage.goto(viewerUrl, { waitUntil: "domcontentloaded" });
	await viewerPage.waitForSelector('[data-testid="session-info-toggle"]');
	await viewerPage.click('[data-testid="session-info-toggle"]');
	await viewerPage.waitForSelector('[data-testid="session-info-restricted"]');
	assert.equal(await viewerPage.locator('[data-testid="session-info-debug-sections"]').count(), 0);
	const viewerInfoText = await viewerPage.textContent('[data-testid="session-info-panel"]');
	assert.equal(viewerInfoText?.includes("Effective prompt"), false);
	assert.equal(viewerInfoText?.includes("sk-live-secret"), false);
	assert.equal(viewerInfoText?.includes("read_file"), false);

	const streamLatencies = [];
	for (let i = 1; i <= 30; i++) {
		const dur = await pageA.evaluate(async (seq) => {
			const bench = window.__ROAM_TRANSCRIPT_BENCH__;
			const markStart = `perf-stream-start-${seq}`;
			const markEnd = `perf-stream-end-${seq}`;
			performance.mark(markStart);
			bench.pushStreamPart({
				sessionId: "perf",
				turnId: "perf-turn-1",
				partSeq: seq,
				kind: "text_delta",
				text: `tok_${seq} `,
				done: seq === 30,
			});
			await new Promise((resolve) => {
				requestAnimationFrame(() => {
					requestAnimationFrame(() => {
						resolve();
					});
				});
			});
			performance.mark(markEnd);
			return performance.measure(`perf-stream-${seq}`, markStart, markEnd).duration;
		}, i);
		streamLatencies.push(dur);
		await delay(33);
	}
	streamLatencies.sort((a, b) => a - b);
	const streamP50 = percentile(streamLatencies, 50);
	const streamP95 = percentile(streamLatencies, 95);
	assert.ok(streamP95 <= 100.0, `Stream part paint p95 ${streamP95}ms exceeded 100ms cap`);

	const scrollBench = await pageA.evaluate(async () => {
		const bench = window.__ROAM_TRANSCRIPT_BENCH__;
		const entries = Array.from({ length: 10000 }, (_, idx) => ({
			seq: idx + 1,
			entryId: `perf-e-${idx + 1}`,
			sessionId: "perf",
			branchId: "main",
			epoch: 1,
			role: idx % 2 === 0 ? "user" : "assistant",
			content: `Virtualized entry #${idx + 1} with **bold** text`,
			createdAtMs: 1700000000000 + idx,
		}));
		bench.loadEntries(entries);
		await new Promise((resolve) => {
			requestAnimationFrame(() => {
				requestAnimationFrame(() => {
					resolve();
				});
			});
		});
		const samples = [];
		for (let i = 0; i < 30; i++) {
			const markStart = `perf-scroll-start-${i}`;
			const markEnd = `perf-scroll-end-${i}`;
			performance.mark(markStart);
			bench.scrollToOffset(((i * 331) % 9900) * 88);
			await new Promise((resolve) => {
				requestAnimationFrame(() => {
					requestAnimationFrame(() => {
						resolve();
					});
				});
			});
			performance.mark(markEnd);
			samples.push(performance.measure(`perf-scroll-${i}`, markStart, markEnd).duration);
		}
		const domRows = document.querySelectorAll('[data-testid^="transcript-entry-"]').length;
		return { samples, domRows };
	});
	scrollBench.samples.sort((a, b) => a - b);
	const scrollP50 = percentile(scrollBench.samples, 50);
	const scrollP95 = percentile(scrollBench.samples, 95);
	assert.ok(scrollP95 <= 100.0, `10k virtualized scroll p95 ${scrollP95}ms exceeded 100ms cap`);
	assert.ok(scrollBench.domRows <= 30, `Expected virtualized DOM rows <= 30, got ${scrollBench.domRows}`);

	assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);
	console.log(
		`PR-37 live dual-browser Chromium E2E PASSED | stream 30 parts/s p50=${streamP50}ms p95=${streamP95}ms | 10k scroll p50=${scrollP50}ms p95=${scrollP95}ms (domRows=${scrollBench.domRows})`,
	);
} finally {
	if (browser) await browser.close();
	await stopProc(serverProc);
	providerServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
}
