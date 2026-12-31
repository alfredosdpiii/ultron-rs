import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const REPO_ROOT = path.resolve(WEB_ROOT, "../..");
const CHROMIUM_EXEC = process.env.CHROMIUM_EXEC || "/usr/bin/chromium";
const COLD_LAUNCH_RUNS = 5;
const COLD_LAUNCH_P95_CAP_MS = 4000;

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

function pickFreePort() {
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
		await delay(40);
	}
	throw new Error(`installed roam server did not become healthy at ${baseUrl}: ${lastErr}`);
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
	return Number(sorted[idx].toFixed(2));
}

function makeIsolatedEnv(baseDir) {
	const env = { ...process.env };
	delete env.ROAM_WEB_DIST_DIR;
	delete env.ULTRON_ROAM_GUEST_HOST;
	const dirs = {
		HOME: path.join(baseDir, "h"),
		ULTRON_SERVER_DIR: path.join(baseDir, "v"),
		ULTRON_CODING_AGENT_DIR: path.join(baseDir, "a"),
		XDG_CONFIG_HOME: path.join(baseDir, "c"),
		XDG_DATA_HOME: path.join(baseDir, "d"),
		XDG_STATE_HOME: path.join(baseDir, "s"),
		XDG_RUNTIME_DIR: path.join(baseDir, "r"),
	};
	for (const d of Object.values(dirs)) mkdirSync(d, { recursive: true });
	return { ...env, ...dirs };
}

async function stopProcess(proc) {
	if (proc.exitCode !== null) return;
	proc.kill("SIGTERM");
	await Promise.race([
		new Promise((resolve) => {
			proc.once("exit", () => {
				resolve(undefined);
			});
		}),
		delay(5000).then(() => {
			if (proc.exitCode === null) proc.kill("SIGKILL");
		}),
	]);
}

const RELEASE_WIDGET_HTML = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Release Widget</title></head>
<body>
<div id="state-out"></div>
<div id="presence-out"></div>
<button id="btn-inc" type="button">Inc</button>
<button id="btn-pres" type="button">Pres</button>
<script>
window.pi.state.watch((val, rev) => {
  document.getElementById("state-out").textContent = JSON.stringify({ val, rev });
});
window.pi.presence.watch((people) => {
  document.getElementById("presence-out").textContent = JSON.stringify(people);
});
document.getElementById("btn-inc").addEventListener("click", () => {
  window.pi.state.change((draft) => {
    draft.count = (typeof draft.count === "number" ? draft.count : 0) + 1;
  });
});
document.getElementById("btn-pres").addEventListener("click", () => {
  window.pi.presence.set({ cursor: 7 });
});
</script>
</body>
</html>`;

const shortTmpBase = existsSync("/tmp") ? "/tmp" : os.tmpdir();
const tmpRoot = mkdtempSync(path.join(shortTmpBase, "rr-"));
const pkgOut = path.join(tmpRoot, "pkg");
const unpackDir = path.join(tmpRoot, "unpack");
const cleanPrefix = path.join(tmpRoot, "prefix");
const emptyCwd = path.join(tmpRoot, "empty-cwd");
mkdirSync(unpackDir, { recursive: true });
mkdirSync(emptyCwd, { recursive: true });

try {
	const pkgStdout = execFileSync(
		"bash",
		[path.join(REPO_ROOT, "scripts/roam-release/package.sh"), "--fast-debug", "--out", pkgOut],
		{ encoding: "utf8", env: { ...process.env, SOURCE_DATE_EPOCH: "1700000000" } },
	);
	const archivePath = pkgStdout.trim().split("\n").slice(-2, -1)[0].trim();
	assert.ok(existsSync(archivePath), `missing archive ${archivePath}`);

	execFileSync("tar", ["-xzf", archivePath, "-C", unpackDir]);
	const bundleDirs = readdirSync(unpackDir).filter((n) => !n.startsWith("."));
	assert.equal(bundleDirs.length, 1);
	const bundleDir = path.join(unpackDir, bundleDirs[0]);

	execFileSync(path.join(bundleDir, "install.sh"), ["--prefix", cleanPrefix], { stdio: "pipe" });
	execFileSync(path.join(cleanPrefix, "share/ultron-roam/verify-bundle.sh"), ["--prefix", cleanPrefix], {
		stdio: "pipe",
	});

	const ultronBin = path.join(cleanPrefix, "bin/ultron");
	const roamBin = path.join(cleanPrefix, "bin/ultron-roam");
	const cliEnv = makeIsolatedEnv(path.join(tmpRoot, "cli-profile"));
	const invoke = (cmd) => execFileSync(cmd[0], cmd.slice(1), { cwd: emptyCwd, env: cliEnv, encoding: "utf8" });

	const [pathsA, pathsB] = [
		[ultronBin, "roam", "paths", "--json"],
		[roamBin, "paths", "--json"],
	].map((cmd) => JSON.parse(invoke(cmd)));
	assert.deepEqual(pathsA, pathsB, "ultron roam paths and ultron-roam paths must agree");
	const [statusA, statusB] = [
		[ultronBin, "roam", "status"],
		[roamBin, "status"],
	].map((cmd) => spawnSync(cmd[0], cmd.slice(1), { cwd: emptyCwd, env: cliEnv, encoding: "utf8" }));
	assert.equal(statusA.status, 1, "stopped ultron roam status must exit 1");
	assert.equal(statusB.status, 1, "stopped ultron-roam status must exit 1");
	assert.equal(statusA.stdout, statusB.stdout, "ultron roam status and ultron-roam status must agree");
	assert.ok(statusA.stdout.includes("stopped"));
	for (const args of [
		[ultronBin, "roam", "config", "check", "--json"],
		[roamBin, "config", "check", "--json"],
	]) {
		invoke(args);
	}

	const browser = await chromium.launch({
		executablePath: CHROMIUM_EXEC,
		headless: true,
		args: ["--no-sandbox", "--disable-dev-shm-usage"],
	});

	try {
		const port = await pickFreePort();
		const baseUrl = `http://127.0.0.1:${port}`;
		const srvEnv = makeIsolatedEnv(path.join(tmpRoot, "live-profile"));
		const serverProc = spawn(roamBin, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
			cwd: emptyCwd,
			env: srvEnv,
			stdio: ["ignore", "pipe", "pipe"],
		});

		const consoleErrors = [];
		const pageErrors = [];

		try {
			await waitForHealth(baseUrl);

			const indexRes = await fetch(`${baseUrl}/`);
			assert.equal(indexRes.status, 200);
			const indexHtml = await indexRes.text();
			assert.ok(indexHtml.includes('<div id="root">'), "installed web-dist index.html not served");

			const loginJson = JSON.parse(
				execFileSync(roamBin, ["login", "--link", "--json"], {
					cwd: emptyCwd,
					env: srvEnv,
					encoding: "utf8",
				}),
			);
			assert.equal(loginJson.ok, true, "ultron-roam login --link --json must succeed");
			assert.ok(typeof loginJson.url === "string" && loginJson.url.includes("redeem#token="));
			const redeemUrl = loginJson.url;

			const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
			const page = await ctx.newPage();
			page.on("console", (msg) => {
				if (msg.type() === "error") consoleErrors.push(msg.text());
			});
			page.on("pageerror", (err) => pageErrors.push(String(err)));

			await page.goto(redeemUrl, { waitUntil: "domcontentloaded" });
			await page.waitForFunction(() => window.__roamAuthState && window.__roamAuthState.ok === true);
			assert.ok(!page.url().includes("token="), "redeem page must scrub owner token from URL bar");
			const storedToken = await page.evaluate(() => window.localStorage.getItem("ultron.roam.token"));
			assert.ok(storedToken && storedToken.length > 8, "redeem must persist session token in localStorage");

			await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });
			await page.waitForSelector("#root > *");
			const manRes = await fetch(`${baseUrl}/manifest.webmanifest?v=3`);
			assert.equal(manRes.status, 200, "PWA manifest.webmanifest must return 200");
			const swRes = await fetch(`${baseUrl}/sw.js`);
			assert.ok([200, 304].includes(swRes.status), `PWA service worker sw.js must be served (got ${swRes.status})`);

			await page.goto(`${baseUrl}/?locale=de`, { waitUntil: "domcontentloaded" });
			await page.waitForSelector("#root > *");
			const htmlLang = await page.evaluate(() => document.documentElement.lang || "");
			assert.ok(htmlLang.length > 0 || (await page.textContent("body"))?.length > 0);

			const createRes = await fetch(`${baseUrl}/_ultron-roam/widgets/create`, {
				method: "POST",
				headers: { "Content-Type": "application/json", "x-roam-principal": "owner" },
				body: JSON.stringify({ widgetId: "release-widget", title: "Release Widget", html: RELEASE_WIDGET_HTML }),
			});
			assert.equal(createRes.status, 200);

			await page.goto(`${baseUrl}/widgets?id=release-widget&version=1&principal=owner&name=Owner`, {
				waitUntil: "domcontentloaded",
			});
			const frame = page.frameLocator('[data-testid="widget-sandbox-iframe"]');
			await frame.locator("#btn-inc").click();
			await frame.locator("#btn-pres").click();
			await frame.locator('#state-out:has-text("count")').waitFor();
			await frame.locator('#presence-out:has-text("cursor")').waitFor();
			const stateText = await frame.locator("#state-out").textContent();
			const presText = await frame.locator("#presence-out").textContent();
			assert.ok(stateText?.includes('"count":1'), `expected pi.state count=1, got ${stateText}`);
			assert.ok(presText?.includes('"cursor":7'), `expected pi.presence cursor=7, got ${presText}`);

			assert.equal(consoleErrors.length, 0, `unexpected console errors: ${consoleErrors.join("; ")}`);
			assert.equal(pageErrors.length, 0, `unexpected page errors: ${pageErrors.join("; ")}`);
			await ctx.close();
		} finally {
			await stopProcess(serverProc);
		}

		const coldSamplesMs = [];
		for (let i = 0; i < COLD_LAUNCH_RUNS; i++) {
			const cPort = await pickFreePort();
			const cUrl = `http://127.0.0.1:${cPort}`;
			const cEnv = makeIsolatedEnv(path.join(tmpRoot, `cold-${i}`));
			const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
			const page = await ctx.newPage();

			const t0 = performance.now();
			const proc = spawn(roamBin, ["server", "--host", "127.0.0.1", "--port", String(cPort), "--no-open"], {
				cwd: emptyCwd,
				env: cEnv,
				stdio: ["ignore", "pipe", "pipe"],
			});
			try {
				await waitForHealth(cUrl);
				const cLogin = JSON.parse(
					execFileSync(roamBin, ["login", "--link", "--json"], {
						cwd: emptyCwd,
						env: cEnv,
						encoding: "utf8",
					}),
				);
				assert.equal(cLogin.ok, true, "cold-launch login --link --json must succeed");
				await page.goto(cLogin.url, { waitUntil: "domcontentloaded" });
				await page.waitForFunction(() => window.__roamAuthState && window.__roamAuthState.ok === true);
				await page.goto(`${cUrl}/`, { waitUntil: "domcontentloaded" });
				await page.waitForSelector("#root > *");
				coldSamplesMs.push(Number((performance.now() - t0).toFixed(2)));
			} finally {
				await ctx.close();
				await stopProcess(proc);
			}
		}

		const sorted = [...coldSamplesMs].sort((a, b) => a - b);
		const p50Ms = percentile(sorted, 50);
		const p95Ms = percentile(sorted, 95);
		const maxMs = sorted[sorted.length - 1];
		assert.ok(
			p95Ms <= COLD_LAUNCH_P95_CAP_MS,
			`cold launch p95 ${p95Ms}ms exceeded cap ${COLD_LAUNCH_P95_CAP_MS}ms`,
		);

		console.log(
			JSON.stringify(
				{
					ok: true,
					cleanRoomInstallVerified: true,
					autoWebDistDiscoveryVerified: true,
					cliParityVerified: true,
					widgetStateAndPresenceVerified: true,
					coldLaunchMs: {
						runs: coldSamplesMs.length,
						samples: coldSamplesMs,
						capMs: COLD_LAUNCH_P95_CAP_MS,
						p50Ms,
						p95Ms,
						maxMs,
					},
				},
				null,
				2,
			),
		);
	} finally {
		await browser.close();
	}
} finally {
	rmSync(tmpRoot, { recursive: true, force: true });
}
