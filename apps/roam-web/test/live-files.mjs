import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import crypto from "node:crypto";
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

function sha256Hex(buf) {
	return crypto.createHash("sha256").update(buf).digest("hex");
}

function scopeHeaders(scope) {
	return {
		"X-Roam-Machine-Id": scope.machineId,
		"X-Roam-Sign-In": scope.signInId,
		"X-Roam-Work-Lease": scope.workLeaseId,
	};
}

async function verifyFilesViewport(browser, baseUrl, tmpDir, viewport, label) {
	const ctx1 = await browser.newContext({ viewport });
	const ctx2 = await browser.newContext({ viewport });
	const page1 = await ctx1.newPage();
	const page2 = await ctx2.newPage();
	const errors = [];
	for (const p of [page1, page2]) {
		p.on("pageerror", (err) => errors.push(err.message));
		p.on("console", (msg) => {
			if (msg.type() === "error" && msg.text().includes("Content Security Policy")) {
				errors.push(msg.text());
			}
		});
	}

	await Promise.all([
		page1.goto(`${baseUrl}/files`, { waitUntil: "domcontentloaded" }),
		page2.goto(`${baseUrl}/files`, { waitUntil: "domcontentloaded" }),
	]);
	await Promise.all([
		page1.waitForSelector('[data-testid="files-view"]'),
		page2.waitForSelector('[data-testid="files-view"]'),
	]);
	await page1.waitForFunction(() => Boolean(window.__ROAM_FILE_SCOPE__));
	await page2.waitForFunction(() => Boolean(window.__ROAM_FILE_SCOPE__));

	const noOverflow = await page1.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
	assert.equal(noOverflow, true, `${label}: horizontal overflow detected`);

	const fixtureName = `fixture-${label}.md`;
	const fixtureContent = Buffer.from(`# Live Fixture (${label})

Verified end-to-end across two viewers.
`);
	const fixtureDigest = sha256Hex(fixtureContent);
	const fixtureFile = path.join(tmpDir, fixtureName);
	writeFileSync(fixtureFile, fixtureContent);

	try {
		await page1.setInputFiles('[data-testid="files-upload-input"]', fixtureFile);
		await page1.waitForSelector(`[data-testid="files-row"][data-file-name="${fixtureName}"]`);
		await page2.waitForSelector(`[data-testid="files-row"][data-file-name="${fixtureName}"]`, { timeout: 6000 });

		await page2.click(`[data-testid="files-row"][data-file-name="${fixtureName}"] button`);
		await page2.waitForSelector('[data-testid="files-preview-text"]');
		const previewText = await page2.textContent('[data-testid="files-preview-text"]');
		assert.ok(previewText?.includes(`Live Fixture (${label})`), `${label}: preview text mismatch`);

		const downloadHref = await page2.getAttribute('[data-testid="files-download-link"]', "href");
		assert.ok(downloadHref, `${label}: missing download link`);
		const dlRes = await fetch(`${baseUrl}${downloadHref}`);
		assert.equal(dlRes.status, 200);
		assert.equal(dlRes.headers.get("content-security-policy"), "sandbox");
		assert.equal(dlRes.headers.get("x-content-type-options"), "nosniff");
		assert.ok(dlRes.headers.get("content-disposition")?.includes("attachment"));
		const dlBytes = Buffer.from(await dlRes.arrayBuffer());
		assert.equal(sha256Hex(dlBytes), fixtureDigest, `${label}: downloaded SHA-256 mismatch`);

		const scope1 = await page1.evaluate(() => window.__ROAM_FILE_SCOPE__);
		const startRes = await fetch(`${baseUrl}/_ultron-roam/files/uploads/start`, {
			method: "POST",
			headers: { ...scopeHeaders(scope1), "Content-Type": "application/json" },
			body: JSON.stringify({
				dir: "",
				filename: `aborted-${label}.txt`,
				totalBytes: 128,
				conflict: "fail",
			}),
		});
		assert.equal(startRes.status, 201);
		const started = await startRes.json();
		const chunkRes = await fetch(
			`${baseUrl}/_ultron-roam/files/uploads/chunk?uploadId=${encodeURIComponent(started.uploadId)}&offset=0`,
			{
				method: "POST",
				headers: scopeHeaders(scope1),
				body: Buffer.alloc(32, 0x41),
			},
		);
		assert.equal(chunkRes.status, 200);
		const cancelRes = await fetch(
			`${baseUrl}/_ultron-roam/files/uploads/cancel?uploadId=${encodeURIComponent(started.uploadId)}`,
			{ method: "POST", headers: scopeHeaders(scope1) },
		);
		assert.equal(cancelRes.status, 200);
		const listRes = await fetch(`${baseUrl}/_ultron-roam/files/list?hidden=1`, { headers: scopeHeaders(scope1) });
		const listed = await listRes.json();
		assert.equal(
			listed.entries.some((e) => e.name.includes(`aborted-${label}`) || e.name.startsWith(".roam-upload-stage-")),
			false,
			`${label}: aborted upload leaked into listing`,
		);

		const revokeRes = await fetch(`${baseUrl}/_ultron-roam/files/grants/revoke`, {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify({ workLeaseId: scope1.workLeaseId }),
		});
		assert.equal(revokeRes.status, 200);
		const deniedRange = await fetch(
			`${baseUrl}/_ultron-roam/files/download?path=${encodeURIComponent(fixtureName)}`,
			{
				headers: { ...scopeHeaders(scope1), Range: "bytes=0-31" },
			},
		);
		assert.equal(deniedRange.status, 403, `${label}: revoked Work grant must return 403`);
		const deniedBody = await deniedRange.text();
		assert.equal(deniedBody.includes("Live Fixture"), false, `${label}: zero file bytes allowed after denial`);

		assert.equal(errors.length, 0, `${label}: browser errors: ${errors.join("; ")}`);
	} finally {
		rmSync(fixtureFile, { force: true });
		await ctx1.close();
		await ctx2.close();
	}
}

async function runTenThousandFilesBenchmark(browser, baseUrl, filesRoot, samples = 32) {
	const tenkDir = path.join(filesRoot, "tenk");
	mkdirSync(tenkDir, { recursive: true });
	for (let i = 0; i < 10000; i++) {
		writeFileSync(path.join(tenkDir, `item-${String(i).padStart(5, "0")}.txt`), "");
	}

	const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const page = await ctx.newPage();
	await page.goto(`${baseUrl}/files?dir=tenk`, { waitUntil: "domcontentloaded" });
	await page.waitForFunction(() => document.querySelectorAll('[data-testid="files-row"]').length === 100);
	const scope = await page.evaluate(() => window.__ROAM_FILE_SCOPE__);

	const browserMarksMs = [];
	const serverSamplesMs = [];
	for (let i = 0; i < samples; i++) {
		const t0 = performance.now();
		const res = await fetch(`${baseUrl}/_ultron-roam/files/list?dir=tenk&offset=0&limit=100`, {
			headers: scopeHeaders(scope),
		});
		assert.equal(res.status, 200);
		const body = await res.json();
		serverSamplesMs.push(Number((performance.now() - t0).toFixed(2)));
		assert.equal(body.total, 10000);
		assert.equal(body.entries.length, 100);

		const bMs = await page.evaluate(async (s) => {
			performance.clearMarks("bench-start");
			performance.clearMarks("bench-end");
			performance.clearMeasures("bench-list");
			performance.mark("bench-start");
			const r = await fetch("/_ultron-roam/files/list?dir=tenk&offset=0&limit=100", {
				headers: {
					"X-Roam-Machine-Id": s.machineId,
					"X-Roam-Sign-In": s.signInId,
					"X-Roam-Work-Lease": s.workLeaseId,
				},
				cache: "no-store",
			});
			const data = await r.json();
			performance.mark("bench-end");
			performance.measure("bench-list", "bench-start", "bench-end");
			const m = performance.getEntriesByName("bench-list").at(-1);
			return { ms: m ? m.duration : 0, rows: data.entries.length, total: data.total };
		}, scope);
		assert.equal(bMs.rows, 100);
		assert.equal(bMs.total, 10000);
		browserMarksMs.push(Number(bMs.ms.toFixed(2)));
	}
	await ctx.close();

	const stats = (arr) => {
		const sorted = [...arr].sort((a, b) => a - b);
		const p50 = sorted[Math.floor(sorted.length * 0.5)];
		const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
		const max = sorted[sorted.length - 1];
		return { samples: arr.length, p50Ms: p50, p95Ms: p95, maxMs: max };
	};
	const server = stats(serverSamplesMs);
	const browserMarks = stats(browserMarksMs);
	assert.ok(server.p95Ms <= 500.0, `server 10k first-100 p95 ${server.p95Ms}ms > 500ms`);
	assert.ok(browserMarks.p95Ms <= 500.0, `browser 10k first-100 p95 ${browserMarks.p95Ms}ms > 500ms`);
	return { filesCount: 10000, windowRows: 100, capMs: 500.0, server, browserMarks };
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-files-e2e-"));
const filesRoot = path.join(tmpDir, "workspace");
mkdirSync(filesRoot, { recursive: true });
const port = await pickFreePort();
const baseUrl = `http://127.0.0.1:${port}`;
const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
	env: {
		...process.env,
		ROAM_WEB_DIST_DIR: DIST_DIR,
		ROAM_FILES_ROOT: filesRoot,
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
		await verifyFilesViewport(browser, baseUrl, tmpDir, { width: 1440, height: 900 }, "desktop-1440x900");
		await verifyFilesViewport(browser, baseUrl, tmpDir, { width: 390, height: 844 }, "phone-390x844");
		const perf = await runTenThousandFilesBenchmark(browser, baseUrl, filesRoot, 32);
		console.log(JSON.stringify({ ok: true, viewports: ["1440x900", "390x844"], perf }, null, 2));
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
