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
		body: JSON.stringify({ token, label: "live-e2e", ...extra }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

async function setPageToken(page, baseUrl, token) {
	await page.addInitScript((tok) => {
		window.__ROAM_BEARER_TOKEN__ = tok;
		window.sessionStorage.setItem("roam.bearer.token", tok);
	}, token);
	await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
	await page.waitForSelector('[data-testid="roam-shell"]');
}

async function verifyShareViewport(browser, baseUrl, ownerToken, viewport, label) {
	const ownerCtx = await browser.newContext({ viewport });
	const partCtx = await browser.newContext({ viewport });
	const ownerPage = await ownerCtx.newPage();
	const partPage = await partCtx.newPage();
	const errors = [];
	for (const p of [ownerPage, partPage]) {
		p.on("pageerror", (err) => errors.push(err.message));
	}

	await setPageToken(ownerPage, baseUrl, ownerToken);

	const noOverflow = await ownerPage.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
	assert.equal(noOverflow, true, `${label}: horizontal overflow detected`);

	if (viewport.width <= 480) {
		const railVisible = await ownerPage.isVisible('[data-testid="phone-rail"]');
		assert.equal(railVisible, true, `${label}: phone rail should be visible`);
	} else {
		const sidebarVisible = await ownerPage.isVisible('[data-testid="desktop-sidebar"]');
		assert.equal(sidebarVisible, true, `${label}: desktop sidebar should be visible`);
		await ownerPage.click('[data-testid="app-switcher-btn"]');
		await ownerPage.waitForSelector('[data-testid="app-switcher-tiles"]');
	}

	await ownerPage.goto(`${baseUrl}/plugins`, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="plugins-view"]');
	const unitText = await ownerPage.textContent('[data-testid="atomic-unit-badge"]');
	assert.ok(unitText?.includes("pi.chrome + pi.things"), `${label}: atomic unit badge missing`);

	await ownerPage.goto(`${baseUrl}/share/root-workspace`, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="share-admin-controls"]');
	await ownerPage.click('[data-testid="mint-invite-btn"]');
	await ownerPage.waitForSelector('[data-testid="invite-url-output"]');
	const inviteUrl = await ownerPage.inputValue('[data-testid="invite-url-output"]');
	const inviteToken = extractTokenFromUrl(inviteUrl);

	const redeemed = await redeemToken(baseUrl, inviteToken, { name: `Alice-${label}` });
	const partToken = redeemed.token;
	const partPersonId = redeemed.personId;
	await setPageToken(partPage, baseUrl, partToken);

	const groupName = `Team-${label}`;
	await ownerPage.fill('[data-testid="group-name-input"]', groupName);
	await ownerPage.click('[data-testid="create-group-btn"]');
	await ownerPage.waitForSelector('[data-testid="share-notice"]');

	await ownerPage.fill('[data-testid="group-member-person-input"]', partPersonId);
	await ownerPage.click('[data-testid="group-add-member-btn"]');
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-notice"]')?.textContent?.includes("Added member"),
	);

	await ownerPage.selectOption('[data-testid="grant-role-select"]', "viewer");
	await ownerPage.click('[data-testid="grant-submit-btn"]');
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-notice"]')?.textContent?.includes("Granted viewer"),
	);

	await partPage.goto(`${baseUrl}/share/child-roadmap`, { waitUntil: "domcontentloaded" });
	await partPage.waitForSelector('[data-testid="share-view"]');
	const partNote = await partPage.textContent('[data-testid="share-private-note"]');
	assert.ok(partNote?.includes("CONFIDENTIAL-ROADMAP-SECRET-42"), `${label}: participant should see child before cutoff`);
	assert.equal(await partPage.locator('[data-testid="share-admin-controls"]').count(), 0);

	const directBefore = await fetch(`${baseUrl}/_ultron-roam/share/state?objectId=child-roadmap`, {
		headers: { Authorization: `Bearer ${partToken}` },
	});
	assert.equal(directBefore.status, 200);

	await ownerPage.goto(`${baseUrl}/share/child-roadmap`, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="share-admin-controls"]');
	await ownerPage.click('[data-testid="share-elevate-btn"]');
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-elevate-btn"]')?.textContent?.includes("Elevated"),
	);

	await ownerPage.fill('[data-testid="override-key-input"]', "theme");
	await ownerPage.fill('[data-testid="override-val-input"]', "dark");
	await ownerPage.click('[data-testid="override-submit-btn"]');
	await ownerPage.waitForSelector('[data-testid="effective-setting-theme"]');

	await ownerPage.click('[data-testid="toggle-private-btn"]');
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-private-flag"]')?.textContent?.includes("Private"),
	);

	await partPage.goto(`${baseUrl}/me`, { waitUntil: "domcontentloaded" });
	await partPage.waitForSelector('[data-testid="me-view"]');
	await partPage.goBack({ waitUntil: "domcontentloaded" });
	await partPage.waitForSelector('[data-testid="share-access-denied"]');
	const bodyAfterCutoff = await partPage.textContent("body");
	assert.equal(
		bodyAfterCutoff?.includes("CONFIDENTIAL-ROADMAP-SECRET-42"),
		false,
		`${label}: stale private detail leaked on back navigation after private cutoff`,
	);

	const directAfterCutoff = await fetch(`${baseUrl}/_ultron-roam/share/state?objectId=child-roadmap`, {
		headers: { Authorization: `Bearer ${partToken}` },
	});
	assert.equal(directAfterCutoff.status, 403, `${label}: direct HTTP must agree (403) after private cutoff`);

	await ownerPage.click('[data-testid="toggle-private-btn"]');
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-private-flag"]')?.textContent?.includes("Inherited"),
	);

	await ownerPage.goto(`${baseUrl}/share/root-workspace`, { waitUntil: "domcontentloaded" });
	await ownerPage.waitForSelector('[data-testid="share-grants-list"]');
	const revokeBtn = ownerPage.locator('[data-testid^="revoke-grant-group-"]').first();
	await revokeBtn.click();
	await ownerPage.waitForFunction(() =>
		document.querySelector('[data-testid="share-notice"]')?.textContent?.includes("Revoked"),
	);

	await partPage.goto(`${baseUrl}/share/root-workspace`, { waitUntil: "domcontentloaded" });
	await partPage.waitForSelector('[data-testid="share-access-denied"]');
	const directAfterRevoke = await fetch(`${baseUrl}/_ultron-roam/share/state?objectId=root-workspace`, {
		headers: { Authorization: `Bearer ${partToken}` },
	});
	assert.equal(directAfterRevoke.status, 403, `${label}: direct HTTP must agree (403) after revoke`);

	assert.deepEqual(errors, [], `${label}: unexpected browser errors: ${errors.join("; ")}`);
	await ownerCtx.close();
	await partCtx.close();
}

async function runSettingsPerfBenchmark(browser, baseUrl, ownerToken, samples = 32) {
	const seedRes = await fetch(`${baseUrl}/_ultron-roam/things-admin/seed-bench`, {
		method: "POST",
		headers: {
			"Content-Type": "application/json",
			Authorization: `Bearer ${ownerToken}`,
			Origin: baseUrl,
		},
		body: JSON.stringify({ objects: 1000, members: 100 }),
	});
	assert.equal(seedRes.status, 200, "seed-bench failed");
	const seeded = await seedRes.json();
	assert.ok(seeded.objects >= 1000, `expected >= 1000 objects, got ${seeded.objects}`);
	assert.ok(seeded.members >= 100, `expected >= 100 members, got ${seeded.members}`);

	const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
	const page = await ctx.newPage();
	await setPageToken(page, baseUrl, ownerToken);

	const durationsMs = [];
	for (let i = 0; i < samples; i++) {
		await page.evaluate(() => window.__ROAM_ROUTER__?.navigate("/me"));
		await page.waitForSelector('[data-testid="me-view"]');

		const ms = await page.evaluate(async () => {
			const start = performance.now();
			window.__ROAM_ROUTER__?.navigate("/settings");
			await new Promise((resolve) => {
				const check = () => {
					const el = document.querySelector('[data-testid="settings-view"]');
					if (el && Number(el.getAttribute("data-object-count")) >= 1000) {
						requestAnimationFrame(() => resolve(undefined));
						return;
					}
					requestAnimationFrame(check);
				};
				requestAnimationFrame(check);
			});
			return performance.now() - start;
		});
		durationsMs.push(Number(ms.toFixed(2)));
	}
	await ctx.close();

	const sorted = [...durationsMs].sort((a, b) => a - b);
	const p50Ms = sorted[Math.floor(sorted.length * 0.5)];
	const p95Ms = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
	const maxMs = sorted[sorted.length - 1];
	assert.ok(p95Ms <= 350.0, `Settings 1000-object/100-member p95 ${p95Ms}ms > 350.0ms`);
	return {
		objects: seeded.objects,
		members: seeded.members,
		samples: durationsMs.length,
		capMs: 350.0,
		p50Ms,
		p95Ms,
		maxMs,
	};
}

const tmpDir = mkdtempSync(path.join(os.tmpdir(), "roam-share-e2e-"));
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
		await verifyShareViewport(browser, baseUrl, ownerToken, { width: 1440, height: 900 }, "desktop-1440x900");
		await verifyShareViewport(browser, baseUrl, ownerToken, { width: 390, height: 844 }, "phone-390x844");
		const perf = await runSettingsPerfBenchmark(browser, baseUrl, ownerToken, 32);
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
