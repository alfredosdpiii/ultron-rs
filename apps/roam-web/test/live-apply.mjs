import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const REPO_ROOT = path.resolve(WEB_ROOT, "../..");
const SERVER_BIN = path.join(REPO_ROOT, "target/debug/ultron-roam");
const GUEST_HOST = path.join(REPO_ROOT, "packages/roam-sdk/src/node/guest-host.mjs");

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
	return "playwright";
}

function resolveChromiumExec() {
	if (process.env.CHROMIUM_EXEC && existsSync(process.env.CHROMIUM_EXEC)) {
		return process.env.CHROMIUM_EXEC;
	}
	for (const candidate of ["/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/google-chrome"]) {
		if (existsSync(candidate)) return candidate;
	}
	return undefined;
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
	throw new Error(`ultron-roam did not become healthy at ${baseUrl}: ${lastErr}`);
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.ceil((p / 100) * sorted.length) - 1);
	return sorted[idx];
}

function runCli(args, env) {
	return spawnSync(SERVER_BIN, args, { encoding: "utf8", env });
}

function runCliJson(args, env, label) {
	const res = runCli(args, env);
	assert.equal(res.status, 0, `${label} failed: ${res.stderr}\n${res.stdout}`);
	return JSON.parse(res.stdout);
}

async function runWarmBenchmark(webPath, originalWeb, instanceDir, baseUrl, expectedPid, env) {
	const samples = 30;
	const timingsMs = [];
	for (let i = 1; i <= samples; i++) {
		const marker = `bench-rev-${i}`;
		const t0 = performance.now();
		writeFileSync(webPath, `${originalWeb}\nexport const BENCH_MARKER = "${marker}";\n`);
		const parsed = runCliJson(["apply", "--dir", instanceDir, "--json"], env, `bench apply ${i}`);
		assert.equal(parsed.status, "live_reload");
		assert.equal(parsed.serverPid, expectedPid);
		const webRes = await fetch(`${baseUrl}/_ultron-roam/plugins/acme.live/web.js?gen=${parsed.generationNum}`);
		assert.equal(webRes.status, 200);
		assert.ok((await webRes.text()).includes(marker));
		timingsMs.push(performance.now() - t0);
	}
	const sorted = [...timingsMs].sort((a, b) => a - b);
	const p50Ms = Number(percentile(sorted, 50).toFixed(2));
	const p95Ms = Number(percentile(sorted, 95).toFixed(2));
	const maxMs = Number(sorted[sorted.length - 1].toFixed(2));
	assert.ok(p95Ms <= 5000.0, `p95 ${p95Ms} ms exceeded 5000.0 ms cap`);
	return { samples, p50Ms, p95Ms, maxMs, capMs: 5000.0 };
}

const pwEntry = resolvePlaywrightEntry();
const { chromium } = await import(pwEntry.startsWith("/") ? pathToFileURL(pwEntry).href : pwEntry);

assert.equal(existsSync(SERVER_BIN), true, `expected built binary at ${SERVER_BIN}`);
assert.equal(existsSync(GUEST_HOST), true, `expected guest host at ${GUEST_HOST}`);

const tempBase = mkdtempSync(path.join(os.tmpdir(), "roam-pr19-e2e-"));
const pluginDir = path.join(tempBase, "acme-live");
const baseWatchDir = path.join(tempBase, "base-watch");
const instanceDir = path.join(tempBase, "instance");
mkdirSync(instanceDir, { recursive: true, mode: 0o700 });
chmodSync(instanceDir, 0o700);
mkdirSync(path.join(baseWatchDir, "crates/roam-server/src"), { recursive: true });
writeFileSync(path.join(baseWatchDir, "crates/roam-server/src/boot.rs"), "pub const BASE_REV: u32 = 1;\n");

const sharedEnv = {
	...process.env,
	ULTRON_ROAM_TRUSTED_PLUGINS: pluginDir,
	ULTRON_ROAM_GUEST_HOST: GUEST_HOST,
	ULTRON_ROAM_BASE_WATCH_DIR: baseWatchDir,
};

let browser;

try {
	runCliJson(
		["plugin", "new", pluginDir, "--name", "acme.live", "--title", "Live Apply Fixture", "--json"],
		sharedEnv,
		"plugin new",
	);

	const port = await pickFreePort();
	const baseUrl = `http://127.0.0.1:${port}`;
	const startReport = runCliJson(
		["start", "--dir", instanceDir, "--port", String(port), "--host", "127.0.0.1", "--no-open", "--json"],
		sharedEnv,
		"start",
	);
	const initialPid = startReport.pid;
	assert.ok(typeof initialPid === "number" && initialPid > 0);
	await waitForHealth(baseUrl);

	const executablePath = resolveChromiumExec();
	browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
	const page = await browser.newPage();
	const pageErrors = [];
	page.on("pageerror", (err) => pageErrors.push(String(err)));

	await page.goto(`${baseUrl}/_ultron-roam/plugins/acme.live/view`, { waitUntil: "domcontentloaded" });
	await page.waitForFunction(() => document.querySelector("main")?.dataset.generation === "1");
	await page.waitForFunction(
		(expectedPid) => document.querySelector("main")?.dataset.serverPid === String(expectedPid),
		initialPid,
	);

	const webPath = path.join(pluginDir, "web.mjs");
	const originalWeb = readFileSync(webPath, "utf8");
	writeFileSync(webPath, `${originalWeb}\nexport const LIVE_MARKER = "gen2-marker";\n`);

	const apply1Json = runCliJson(["apply", "--dir", instanceDir, "--json"], sharedEnv, "apply1");
	assert.equal(apply1Json.status, "live_reload");
	assert.equal(apply1Json.generationId, "gen_2");
	assert.equal(apply1Json.serverPid, initialPid, "live reload must NOT change server PID");

	const apply2Json = runCliJson(["apply", "--dir", instanceDir, "--json"], sharedEnv, "apply2");
	assert.equal(apply2Json.status, "no_op");
	assert.equal(apply2Json.generationId, "gen_2");
	assert.equal(apply2Json.serverPid, initialPid);

	await page.waitForFunction(() => document.querySelector("main")?.dataset.generation === "2");
	const webText = await page.textContent('[data-testid="web-source-preview"]');
	assert.ok(webText && webText.includes("gen2-marker"), "open tab must receive updated web bundle");
	assert.equal(await page.getAttribute("main", "data-server-pid"), String(initialPid));

	writeFileSync(webPath, "export const BROKEN = (((;\n");
	const brokenApply = runCli(["apply", "--dir", instanceDir, "--json"], sharedEnv);
	assert.notEqual(brokenApply.status, 0, "broken code apply must fail");
	const statusAfterBroken = await (await fetch(`${baseUrl}/_ultron-roam/control/status`)).json();
	assert.equal(statusAfterBroken.generationId, "gen_2");
	assert.equal(statusAfterBroken.serverPid, initialPid);

	writeFileSync(webPath, `${originalWeb}\nexport const LIVE_MARKER = "gen2-marker";\n`);
	writeFileSync(path.join(baseWatchDir, "crates/roam-server/src/boot.rs"), "pub const BASE_REV: u32 = 2;\n");
	const baseApplyJson = runCliJson(["apply", "--dir", instanceDir, "--json"], sharedEnv, "base apply");
	assert.equal(baseApplyJson.status, "restart_required");
	assert.equal(baseApplyJson.generationId, "gen_2");
	assert.deepEqual(baseApplyJson.restartNeeded, ["crates/roam-server/src/boot.rs"]);

	const restartReport = runCliJson(["restart", "--dir", instanceDir, "--no-open", "--json"], sharedEnv, "restart");
	const restartedPid = restartReport.pid;
	assert.ok(restartedPid > 0 && restartedPid !== initialPid, "restart must spawn a new server PID");
	await waitForHealth(baseUrl);

	const bench = await runWarmBenchmark(webPath, originalWeb, instanceDir, baseUrl, restartedPid, sharedEnv);
	assert.deepEqual(pageErrors, []);

	console.log(
		JSON.stringify({
			ok: true,
			initialPid,
			restartedPid,
			apply1Status: apply1Json.status,
			apply1Gen: apply1Json.generationId,
			apply2Status: apply2Json.status,
			brokenApplyExit: brokenApply.status,
			baseApplyStatus: baseApplyJson.status,
			restartNeeded: baseApplyJson.restartNeeded,
			bench,
		}),
	);
} finally {
	if (browser) await browser.close();
	runCli(["stop", "--dir", instanceDir, "--json"], sharedEnv);
	rmSync(tempBase, { recursive: true, force: true });
}
