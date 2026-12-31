import assert from "node:assert/strict";
import { spawn } from "node:child_process";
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

function scopeHeaders(scope) {
	return {
		"X-Roam-Machine-Id": scope.machineId,
		"X-Roam-Sign-In": scope.signInId,
		"X-Roam-Work-Lease": scope.workLeaseId,
	};
}

async function seedSameNamedPeople(baseUrl, scope) {
	const res = await fetch(`${baseUrl}/_ultron-roam/mentions/sources/register`, {
		method: "POST",
		headers: { ...scopeHeaders(scope), "Content-Type": "application/json" },
		body: JSON.stringify({
			candidates: [
				{
					kind: "person",
					targetId: "person-ada-eng",
					displayLabel: "Ada Lovelace",
					secondaryLabel: "Engineering",
					expansionBody: "Ada Lovelace (Engineering, id=person-ada-eng)",
				},
				{
					kind: "person",
					targetId: "person-ada-ops",
					displayLabel: "Ada Lovelace",
					secondaryLabel: "Operations",
					expansionBody: "Ada Lovelace (Operations, id=person-ada-ops)",
				},
			],
		}),
	});
	assert.equal(res.status, 200, "failed to seed same-named people");
}

async function verifyMentionsViewport(browser, baseUrl, filesRoot, viewport, label) {
	const secretMarker = `SECRET_FILE_LEAK_GUARD_${label}`;
	const fileName = `revoked-${label}.md`;
	writeFileSync(path.join(filesRoot, fileName), `# Confidential\n${secretMarker}\n`);

	const ctx = await browser.newContext({ viewport });
	const page = await ctx.newPage();
	const errors = [];
	page.on("pageerror", (err) => errors.push(err.message));

	await page.goto(`${baseUrl}/composer`, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="composer-view"]');
	await page.waitForFunction(() => Boolean(window.__ROAM_MENTION_SCOPE__));

	const noOverflow = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
	assert.equal(noOverflow, true, `${label}: horizontal overflow detected`);

	const scope = await page.evaluate(() => window.__ROAM_MENTION_SCOPE__);
	await seedSameNamedPeople(baseUrl, scope);

	// Type @Ada to trigger picker with two same-named people and select the second one (person-ada-ops).
	const input = page.locator('[data-testid="composer-view"] [data-testid="composer-input"]');
	await input.click();
	await input.fill("@Ada");
	await page.waitForSelector('[data-testid="mention-option"][data-mention-id="person-ada-ops"]');
	await page.waitForSelector('[data-testid="mention-option"][data-mention-id="person-ada-eng"]');
	await page.click('[data-testid="mention-option"][data-mention-id="person-ada-ops"]');

	// Now type @revoked- to pick the file from live machine files.
	await input.type(`check @revoked-${label}`);
	await page.waitForSelector(`[data-testid="mention-option"][data-mention-id="${fileName}"]`);
	await page.click(`[data-testid="mention-option"][data-mention-id="${fileName}"]`);

	// Verify both distinct chips rendered in the composer.
	await page.waitForSelector('[data-testid="mention-chip"][data-mention-id="person-ada-ops"]');
	await page.waitForSelector(`[data-testid="mention-chip"][data-mention-id="${fileName}"]`);

	// Revoke file access via PR-31 grant revocation before sending.
	const revokeRes = await fetch(`${baseUrl}/_ultron-roam/files/grants/revoke`, {
		method: "POST",
		headers: { ...scopeHeaders(scope), "Content-Type": "application/json" },
		body: JSON.stringify({ workLeaseId: scope.workLeaseId }),
	});
	assert.equal(revokeRes.status, 200, `${label}: grant revoke failed`);

	// Send through server/worker resolve-at-send.
	await page.click('[data-testid="composer-send-btn"]');
	await page.waitForSelector('[data-testid="mention-refusal-disclosure"]');
	await page.waitForSelector('[data-testid="composer-trace"]');

	const outcome = await page.evaluate(() => window.__ROAM_LAST_MENTION_OUTCOME__);
	assert.ok(outcome, `${label}: missing outcome`);
	assert.equal(outcome.refusedCount, 1, `${label}: expected 1 refused file mention`);
	assert.equal(outcome.renderedXml.includes(secretMarker), false, `${label}: leaked revoked file content!`);

	const personTrace = outcome.trace.find((t) => t.kind === "person");
	assert.equal(personTrace?.targetId, "person-ada-ops", `${label}: wrong same-named person ID in trace`);
	assert.equal(personTrace?.status, "expanded", `${label}: person should remain expanded`);

	const fileTrace = outcome.trace.find((t) => t.kind === "path");
	assert.equal(fileTrace?.targetId, fileName);
	assert.equal(fileTrace?.status, "refused", `${label}: revoked file must be refused`);

	const disclosureText = await page.textContent('[data-testid="mention-refusal-disclosure"]');
	assert.ok(disclosureText?.includes(fileName), `${label}: refusal disclosure missing file name`);
	assert.deepEqual(errors, [], `${label}: unexpected page errors`);

	await ctx.close();
}

async function runTenThousandCandidatesBenchmark(browser, baseUrl, samples = 32) {
	const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const page = await ctx.newPage();
	await page.goto(`${baseUrl}/composer`, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="composer-view"]');
	await page.waitForFunction(() => Boolean(window.__ROAM_MENTION_SCOPE__));
	const scope = await page.evaluate(() => window.__ROAM_MENTION_SCOPE__);

	// Seed 10,000 visible candidates in 5 batches of 2,000.
	for (let batch = 0; batch < 5; batch += 1) {
		const candidates = [];
		for (let i = 0; i < 2000; i += 1) {
			const idx = batch * 2000 + i;
			candidates.push({
				kind: "thing",
				targetId: `bench-item-${String(idx).padStart(5, "0")}`,
				displayLabel: `Bench Candidate ${String(idx).padStart(5, "0")}`,
				secondaryLabel: "catalog",
				expansionBody: `Item ${idx}`,
			});
		}
		const res = await fetch(`${baseUrl}/_ultron-roam/mentions/sources/register`, {
			method: "POST",
			headers: { ...scopeHeaders(scope), "Content-Type": "application/json" },
			body: JSON.stringify({ candidates }),
		});
		assert.equal(res.status, 200, `batch ${batch} seed failed`);
	}

	const input = page.locator('[data-testid="composer-view"] [data-testid="composer-input"]');
	const latencies = [];

	// Warmup 3 samples
	for (let w = 0; w < 3; w += 1) {
		await input.fill(`@Bench Candidate 0${w}`);
		await page.waitForSelector('[data-testid="mention-picker"]');
	}

	for (let s = 0; s < samples; s += 1) {
		const q = `@Bench Candidate ${String(s % 10).padStart(2, "0")}`;
		await page.evaluate(() => {
			window.__ROAM_MENTION_LAST_LOOKUP_MS__ = undefined;
		});
		await input.fill(q);
		await page.waitForFunction(() => typeof window.__ROAM_MENTION_LAST_LOOKUP_MS__ === "number");
		const ms = await page.evaluate(() => window.__ROAM_MENTION_LAST_LOOKUP_MS__);
		const optionCount = await page.locator('[data-testid="mention-option"]').count();
		assert.equal(optionCount, 20, `expected top 20 suggestions, got ${optionCount}`);
		latencies.push(ms);
	}

	latencies.sort((a, b) => a - b);
	const p50 = latencies[Math.floor(latencies.length * 0.5)] ?? 0;
	const p95 = latencies[Math.min(latencies.length - 1, Math.ceil(latencies.length * 0.95) - 1)] ?? 0;
	const max = latencies[latencies.length - 1] ?? 0;
	await ctx.close();

	assert.ok(p95 <= 150.0, `p95 latency ${p95.toFixed(2)} ms exceeded 150.0 ms budget`);
	return {
		candidates: 10000,
		samples: latencies.length,
		p50Ms: Number(p50.toFixed(2)),
		p95Ms: Number(p95.toFixed(2)),
		maxMs: Number(max.toFixed(2)),
		budgetMs: 150.0,
	};
}

assert.ok(existsSync(DIST_DIR), `missing built dist dir at ${DIST_DIR}`);
assert.ok(existsSync(SERVER_BIN), `missing server binary at ${SERVER_BIN}`);

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-live-mentions-"));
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
		await verifyMentionsViewport(browser, baseUrl, filesRoot, { width: 1440, height: 900 }, "desktop-1440x900");
		await verifyMentionsViewport(browser, baseUrl, filesRoot, { width: 390, height: 844 }, "phone-390x844");
		const perf = await runTenThousandCandidatesBenchmark(browser, baseUrl, 32);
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
