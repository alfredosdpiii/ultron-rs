import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import zlib from "node:zlib";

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

function crc32(buf) {
	let c = 0xffffffff;
	for (let i = 0; i < buf.length; i++) {
		c ^= buf[i];
		for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
	}
	return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
	const typeBuf = Buffer.from(type, "ascii");
	const lenBuf = Buffer.alloc(4);
	lenBuf.writeUInt32BE(data.length, 0);
	const crcInput = Buffer.concat([typeBuf, data]);
	const crcBuf = Buffer.alloc(4);
	crcBuf.writeUInt32BE(crc32(crcInput), 0);
	return Buffer.concat([lenBuf, typeBuf, data, crcBuf]);
}

function makeOneMibValidPng() {
	const width = 64;
	const height = 64;
	const sig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
	const ihdr = Buffer.alloc(13);
	ihdr.writeUInt32BE(width, 0);
	ihdr.writeUInt32BE(height, 4);
	ihdr[8] = 8;
	ihdr[9] = 2;
	ihdr[10] = 0;
	ihdr[11] = 0;
	ihdr[12] = 0;

	const rawScanlines = Buffer.alloc(height * (1 + width * 3));
	for (let y = 0; y < height; y++) {
		const rowOff = y * (1 + width * 3);
		rawScanlines[rowOff] = 0;
		for (let x = 0; x < width; x++) {
			rawScanlines[rowOff + 1 + x * 3] = (x * 4) & 0xff;
			rawScanlines[rowOff + 2 + x * 3] = (y * 4) & 0xff;
			rawScanlines[rowOff + 3 + x * 3] = 180;
		}
	}
	const idat = zlib.deflateSync(rawScanlines);
	const padBytes = Buffer.alloc(1024 * 1024, 0x61);
	const textPayload = Buffer.concat([Buffer.from([0x43, 0x6f, 0x6d, 0x6d, 0x65, 0x6e, 0x74, 0x00]), padBytes]);
	return Buffer.concat([
		sig,
		pngChunk("IHDR", ihdr),
		pngChunk("tEXt", textPayload),
		pngChunk("IDAT", idat),
		pngChunk("IEND", Buffer.alloc(0)),
	]);
}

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
	const idx = url.indexOf("#token=");
	assert.ok(idx !== -1, `missing #token= in ${url}`);
	return url.slice(idx + "#token=".length).trim();
}

async function apiJson(baseUrl, method, urlPath, token, body) {
	const headers = { Origin: baseUrl };
	if (token) headers.Authorization = `Bearer ${token}`;
	if (body !== undefined) headers["Content-Type"] = "application/json";
	const res = await fetch(`${baseUrl}${urlPath}`, {
		method,
		headers,
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	const data = await res.json();
	return { status: res.status, data };
}

function startFixtureProvider(port, oneMibPngBase64, stats) {
	return new Promise((resolve, reject) => {
		const server = http.createServer((req, res) => {
			const chunks = [];
			req.on("data", (c) => chunks.push(c));
			req.on("end", () => {
				stats.hits += 1;
				stats.paths.push(req.url || "");
				if (req.url === "/classify") {
					const payload = JSON.stringify({
						answers: [
							{
								questionId: "urgency",
								label: "high",
								confidence: 0.94,
								probabilities: { high: 0.94, low: 0.06 },
							},
						],
						usage: { inputTokens: 18, outputTokens: 6, costUsdMicros: 2000, latencyMs: 3 },
					});
					res.writeHead(200, { "Content-Type": "application/json", Connection: "close" });
					res.end(payload);
					return;
				}
				if (req.url === "/image-gen") {
					const payload = JSON.stringify({
						images: [{ mimeType: "image/png", dataBase64: oneMibPngBase64 }],
						revisedPrompt: "fixture 1MiB lighthouse",
						usage: { inputTokens: 14, outputTokens: 0, costUsdMicros: 40000, latencyMs: 8 },
					});
					res.writeHead(200, { "Content-Type": "application/json", Connection: "close" });
					res.end(payload);
					return;
				}
				res.writeHead(404);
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

function spawnServer(port, env) {
	const proc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
		env,
		stdio: ["ignore", "pipe", "pipe"],
	});
	return proc;
}

async function stopServer(proc) {
	if (!proc || proc.killed) return;
	proc.kill("SIGTERM");
	const exited = new Promise((resolve) => {
		proc.once("exit", resolve);
	});
	await Promise.race([
		exited,
		delay(5000).then(() => {
			if (!proc.killed) proc.kill("SIGKILL");
		}),
	]);
}

assert.ok(existsSync(DIST_DIR), `Missing built web dist at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `Missing ultron-roam binary at ${SERVER_BIN}`);

const oneMibPng = makeOneMibValidPng();
assert.ok(oneMibPng.length >= 1024 * 1024, `expected >= 1 MiB PNG, got ${oneMibPng.length}`);
const oneMibPngBase64 = oneMibPng.toString("base64");

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-model-tools-e2e-"));
const serverPort = await pickFreePort();
const fixturePort = await pickFreePort();
const baseUrl = `http://127.0.0.1:${serverPort}`;
const stats = { hits: 0, paths: [] };
const fixtureServer = await startFixtureProvider(fixturePort, oneMibPngBase64, stats);

const serverEnv = {
	...process.env,
	ROAM_WEB_DIST_DIR: DIST_DIR,
	XDG_DATA_HOME: path.join(tmpDir, "data"),
	XDG_STATE_HOME: path.join(tmpDir, "state"),
	XDG_RUNTIME_DIR: path.join(tmpDir, "run"),
};

let serverProc = spawnServer(serverPort, serverEnv);

try {
	await waitForHealth(baseUrl);
	const loginOut = execFileSync(SERVER_BIN, ["login", "--link", "--json"], {
		env: serverEnv,
		encoding: "utf8",
	});
	const ownerLinkToken = extractTokenFromUrl(JSON.parse(loginOut).url);
	const redeemed = await apiJson(baseUrl, "POST", "/_ultron-roam/redeem", null, {
		token: ownerLinkToken,
		label: "live-model-tools-e2e",
		kind: "owner",
	});
	assert.equal(redeemed.status, 200, `redeem failed: ${JSON.stringify(redeemed)}`);
	const ownerToken = redeemed.data.token;

	const regImg = await apiJson(baseUrl, "POST", "/_ultron-roam/model-calls/models", ownerToken, {
		modelId: "fixture-image-1m",
		providerId: "local-fixture",
		displayName: "Fixture Image 1MiB",
		capabilities: ["image_gen"],
		endpointUrl: `http://127.0.0.1:${fixturePort}/image-gen`,
		enabled: true,
		estimatedCostUsdMicros: 40000,
		maxImageBytes: 4 * 1024 * 1024,
		allowedImageMimes: ["image/png"],
	});
	assert.equal(regImg.status, 200);

	const regCls = await apiJson(baseUrl, "POST", "/_ultron-roam/model-calls/models", ownerToken, {
		modelId: "fixture-classifier",
		providerId: "local-fixture",
		displayName: "Fixture Classifier",
		capabilities: ["classify"],
		endpointUrl: `http://127.0.0.1:${fixturePort}/classify`,
		enabled: true,
		estimatedCostUsdMicros: 2000,
		maxImageBytes: 4 * 1024 * 1024,
		allowedImageMimes: ["image/png"],
	});
	assert.equal(regCls.status, 200);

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

		await page.goto(`${baseUrl}/model-tools`, { waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="model-tools-view"]');
		await page.waitForSelector('[data-testid="image-model-select"] option[value="fixture-image-1m"]', { state: "attached" });
		await page.waitForSelector('[data-testid="classify-model-select"] option[value="fixture-classifier"]', { state: "attached" });

		const imgOptions = await page.$$eval('[data-testid="image-model-select"] option', (els) =>
			els.map((e) => e.getAttribute("value")),
		);
		const clsOptions = await page.$$eval('[data-testid="classify-model-select"] option', (els) =>
			els.map((e) => e.getAttribute("value")),
		);
		assert.deepEqual(imgOptions, ["fixture-image-1m"]);
		assert.deepEqual(clsOptions, ["fixture-classifier"]);

		await page.click('[data-testid="run-image-gen-btn"]');
		await page.waitForSelector('[data-testid="model-tools-error"]');
		const errText = await page.textContent('[data-testid="model-tools-error"]');
		assert.ok(errText && errText.includes("cost_consent_required"), `unexpected error: ${errText}`);
		assert.equal(stats.hits, 0, "provider must not be called without explicit cost consent");

		await page.check('[data-testid="cost-consent-checkbox"]');
		const renderSamplesMs = [];
		for (let i = 0; i < 5; i++) {
			const beforeCount = await page.locator('[data-testid="durable-image"][data-render-ms]').count();
			await page.click('[data-testid="run-image-gen-btn"]');
			await page.waitForFunction(
				(expected) => document.querySelectorAll('[data-testid="durable-image"][data-render-ms]').length > expected,
				beforeCount,
			);
			const latestMs = await page.evaluate(() => {
				const el = document.querySelector('[data-testid="durable-image"][data-render-ms]');
				return el ? Number.parseFloat(el.getAttribute("data-render-ms") || "9999") : 9999;
			});
			renderSamplesMs.push(latestMs);
		}

		const imgInfo = await page.evaluate(() => {
			const img = document.querySelector('[data-testid="durable-image"]');
			const bytes = document.querySelector('[data-testid="image-bytes"]');
			return {
				width: img ? Number.parseInt(img.getAttribute("data-width") || "0", 10) : 0,
				height: img ? Number.parseInt(img.getAttribute("data-height") || "0", 10) : 0,
				bytesText: bytes ? bytes.textContent : "",
			};
		});
		assert.equal(imgInfo.width, 64, "1 MiB image must decode to 64px width");
		assert.equal(imgInfo.height, 64, "1 MiB image must decode to 64px height");
		assert.ok(imgInfo.bytesText.includes(String(oneMibPng.length)), `expected byteLen in ${imgInfo.bytesText}`);

		await page.click('[data-testid="run-classify-btn"]');
		await page.waitForSelector('[data-testid="classify-label"]');
		const labelText = await page.textContent('[data-testid="classify-label"]');
		assert.equal(labelText, "high");

		const toggleImg = await apiJson(baseUrl, "POST", "/_ultron-roam/model-calls/models/toggle", ownerToken, {
			modelId: "fixture-image-1m",
			enabled: false,
		});
		assert.equal(toggleImg.status, 200);
		const toggleCls = await apiJson(baseUrl, "POST", "/_ultron-roam/model-calls/models/toggle", ownerToken, {
			modelId: "fixture-classifier",
			enabled: false,
		});
		assert.equal(toggleCls.status, 200);

		const hitsBeforeRestart = stats.hits;
		await stopServer(serverProc);
		serverProc = spawnServer(serverPort, serverEnv);
		await waitForHealth(baseUrl);

		await page.reload({ waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="model-tools-view"]');
		await page.waitForSelector('[data-testid="durable-image"][data-render-ms]');
		await page.waitForSelector('[data-testid="classify-label"]');

		const afterRestart = await page.evaluate(() => {
			const img = document.querySelector('[data-testid="durable-image"]');
			const label = document.querySelector('[data-testid="classify-label"]');
			return {
				width: img ? Number.parseInt(img.getAttribute("data-width") || "0", 10) : 0,
				height: img ? Number.parseInt(img.getAttribute("data-height") || "0", 10) : 0,
				label: label ? label.textContent : "",
			};
		});
		assert.equal(afterRestart.width, 64, "stored image must render after restart & disable");
		assert.equal(afterRestart.height, 64);
		assert.equal(afterRestart.label, "high", "stored classify label must render after restart & disable");
		assert.equal(
			stats.hits,
			hitsBeforeRestart,
			`ZERO outbound fixture requests allowed after disable & restart (before=${hitsBeforeRestart}, after=${stats.hits})`,
		);
		assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join("; ")}`);

		const sorted = [...renderSamplesMs].sort((a, b) => a - b);
		const p50 = percentile(sorted, 50);
		const p95 = percentile(sorted, 95);
		assert.ok(p95 <= 500.0, `1 MiB image card render p95=${p95.toFixed(2)}ms exceeded 500.0ms cap`);
		console.log(
			JSON.stringify({
				status: "passed",
				pngBytes: oneMibPng.length,
				samplesMs: sorted.map((n) => Number(n.toFixed(2))),
				p50Ms: Number(p50.toFixed(2)),
				p95Ms: Number(p95.toFixed(2)),
				fixtureHitsBeforeRestart: hitsBeforeRestart,
				fixtureHitsAfterDisableAndRestart: stats.hits,
			}),
		);
	} finally {
		await browser.close();
	}
} finally {
	await stopServer(serverProc);
	fixtureServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
}
