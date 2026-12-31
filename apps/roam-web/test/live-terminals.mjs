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

async function redeemToken(baseUrl, token) {
	const res = await fetch(`${baseUrl}/_ultron-roam/redeem`, {
		method: "POST",
		headers: { "Content-Type": "application/json", Origin: baseUrl },
		body: JSON.stringify({ token, label: "live-terminals-e2e" }),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `redeem failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

async function apiPost(baseUrl, bearer, route, payload) {
	const res = await fetch(`${baseUrl}${route}`, {
		method: "POST",
		headers: {
			"Content-Type": "application/json",
			Origin: baseUrl,
			Authorization: `Bearer ${bearer}`,
		},
		body: JSON.stringify(payload),
	});
	const body = await res.json();
	assert.equal(res.status, 200, `POST ${route} failed (${res.status}): ${JSON.stringify(body)}`);
	return body;
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.floor((p / 100) * sorted.length));
	return sorted[idx];
}

function isPidAlive(pid) {
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

async function main() {
	assert.ok(existsSync(DIST_DIR), `missing web dist at ${DIST_DIR}; run pnpm --dir apps/roam-web run build`);
	assert.ok(existsSync(SERVER_BIN), `missing server binary at ${SERVER_BIN}; build ultron-roam-cli first`);

	const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "roam-live-terminals-"));
	const dataDir = path.join(tmpRoot, "data");
	const stateDir = path.join(tmpRoot, "state");
	const runtimeDir = path.join(tmpRoot, "run");
	const port = await pickFreePort();
	const baseUrl = `http://127.0.0.1:${port}`;
	const env = {
		...process.env,
		ROAM_WEB_DIST_DIR: DIST_DIR,
		XDG_DATA_HOME: dataDir,
		XDG_STATE_HOME: stateDir,
		XDG_RUNTIME_DIR: runtimeDir,
	};

	const serverProc = spawn(SERVER_BIN, ["server", "--host", "127.0.0.1", "--port", String(port), "--no-open"], {
		env,
		stdio: ["ignore", "pipe", "pipe"],
	});

	let browser = null;
	try {
		await waitForHealth(baseUrl);
		const ownerLinkRaw = execFileSync(SERVER_BIN, ["login", "--link", "--json"], { env, encoding: "utf8" });
		const ownerLink = JSON.parse(ownerLinkRaw);
		const redeemed = await redeemToken(baseUrl, extractTokenFromUrl(ownerLink.url));
		const bearer = redeemed.token;

		const opened = await apiPost(baseUrl, bearer, "/_ultron-roam/terminals", {
			program: "/bin/sh",
			args: ["-c", "i=1; while [ $i -le 400 ]; do echo LIVE_TICK:$i; i=$((i+1)); sleep 0.05; done"],
			cols: 80,
			rows: 24,
		});
		const termId = opened.terminal.id;
		const termPid = opened.terminal.pid;
		assert.ok(termId, "terminal id present");
		assert.ok(typeof termPid === "number" && termPid > 0, `expected real OS pid, got ${termPid}`);
		assert.ok(isPidAlive(termPid), `OS process ${termPid} must be alive`);

		browser = await chromium.launch({ executablePath: CHROMIUM_EXEC, headless: true });
		const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
		const page = await context.newPage();
		page.on("pageerror", (err) => console.error("[pageerror]", err));
		await page.addInitScript((tok) => {
			window.__ROAM_BEARER_TOKEN__ = tok;
			window.sessionStorage.setItem("roam.bearer.token", tok);
		}, bearer);

		await page.goto(`${baseUrl}/terminals?id=${encodeURIComponent(termId)}`, { waitUntil: "domcontentloaded" });
		await page.waitForSelector('[data-testid="terminal-pane"]');
		await page.waitForSelector('[data-testid="terminal-persistence-warning"]');
		await page.waitForSelector('[data-testid="terminal-key-row"]');
		await page.waitForFunction(
			() => {
				const el = document.querySelector('[data-testid="terminal-pane"]');
				return el && Number(el.getAttribute("data-terminal-seq") || "0") > 0;
			},
			{ timeout: 10_000 },
		);

		const idBefore = await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-id");
		const pidBefore = Number(await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-pid"));
		const seqBefore = Number(await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-seq"));
		assert.equal(idBefore, termId);
		assert.equal(pidBefore, termPid);
		assert.ok(seqBefore > 0, `expected seqBefore > 0, got ${seqBefore}`);

		await page.goto(`${baseUrl}/coding`, { waitUntil: "domcontentloaded" });
		await delay(250);
		await page.goto(`${baseUrl}/terminals?id=${encodeURIComponent(termId)}`, { waitUntil: "domcontentloaded" });
		await page.waitForFunction(
			(prev) => {
				const el = document.querySelector('[data-testid="terminal-pane"]');
				return el && Number(el.getAttribute("data-terminal-seq") || "0") > prev;
			},
			seqBefore,
			{ timeout: 10_000 },
		);
		const idAfter = await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-id");
		const pidAfter = Number(await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-pid"));
		const seqAfter = Number(await page.getAttribute('[data-testid="terminal-pane"]', "data-terminal-seq"));
		assert.equal(idAfter, termId);
		assert.equal(pidAfter, termPid);
		assert.ok(seqAfter > seqBefore, `expected seqAfter (${seqAfter}) > seqBefore (${seqBefore})`);

		const viewerTicket = await apiPost(baseUrl, bearer, "/_ultron-roam/terminals/ticket", {
			id: termId,
			principal: "guest-viewer",
			writable: false,
		});
		const revokedCloseCode = await page.evaluate(
			async ({ base, tid, tkt, tok }) => {
				const wsBase = base.replace(/^http:/, "ws:");
				const ws = new WebSocket(
					`${wsBase}/_ultron-roam/terminals/ws?id=${encodeURIComponent(tid)}&ticket=${encodeURIComponent(tkt)}&afterSeq=0`,
					["roam.terminals.v1", `pi.token.${tok}`],
				);
				await new Promise((resolve, reject) => {
					ws.onopen = resolve;
					ws.onerror = () => reject(new Error("viewer ws failed"));
				});
				const closedPromise = new Promise((resolve) => {
					ws.onclose = (ev) => resolve(ev.code);
				});
				await fetch(`${base}/_ultron-roam/terminals/revoke`, {
					method: "POST",
					headers: { "Content-Type": "application/json", Authorization: `Bearer ${tok}` },
					body: JSON.stringify({ id: tid, principal: "guest-viewer" }),
				});
				return await closedPromise;
			},
			{ base: baseUrl, tid: termId, tkt: viewerTicket.ticket.ticketId, tok: bearer },
		);
		assert.equal(revokedCloseCode, 4003, `revoked viewer must lose socket with 4003, got ${revokedCloseCode}`);

		const echoTerm = await apiPost(baseUrl, bearer, "/_ultron-roam/terminals", {
			program: "/bin/sh",
			args: [
				"-c",
				"(while true; do head -c 16384 /dev/zero | tr '\\0' 'x'; printf '\\n'; sleep 0.015; done) & cat",
			],
			cols: 80,
			rows: 24,
		});
		const echoTicket = await apiPost(baseUrl, bearer, "/_ultron-roam/terminals/ticket", {
			id: echoTerm.terminal.id,
			writable: true,
		});
		const samplesMs = await page.evaluate(
			async ({ base, tid, tkt, tok }) => {
				const wsBase = base.replace(/^http:/, "ws:");
				const ws = new WebSocket(
					`${wsBase}/_ultron-roam/terminals/ws?id=${encodeURIComponent(tid)}&ticket=${encodeURIComponent(tkt)}&afterSeq=0`,
					["roam.terminals.v1", `pi.token.${tok}`],
				);
				await new Promise((resolve, reject) => {
					ws.onopen = resolve;
					ws.onerror = () => reject(new Error("echo ws failed"));
				});
				const results = [];
				for (let i = 0; i < 20; i++) {
					const marker = `K${i}Z`;
					const t0 = performance.now();
					const echoed = new Promise((resolve) => {
						ws.onmessage = (ev) => {
							if (typeof ev.data === "string" && ev.data.includes(marker)) {
								ws.onmessage = null;
								resolve(performance.now() - t0);
							}
						};
					});
					ws.send(JSON.stringify({ type: "input", data: `${marker}\r` }));
					results.push(await echoed);
				}
				ws.close(1000, "perf-done");
				return results;
			},
			{ base: baseUrl, tid: echoTerm.terminal.id, tkt: echoTicket.ticket.ticketId, tok: bearer },
		);
		await apiPost(baseUrl, bearer, "/_ultron-roam/terminals/close", { id: echoTerm.terminal.id });
		const sorted = [...samplesMs].sort((a, b) => a - b);
		const p50 = percentile(sorted, 50);
		const p95 = percentile(sorted, 95);
		console.log(`[live-terminals] key-to-echo under 1 MiB/s loopback: p50=${p50.toFixed(2)}ms p95=${p95.toFixed(2)}ms`);
		assert.ok(p95 <= 100.0, `key-to-echo p95 ${p95.toFixed(2)}ms exceeded 100.0ms cap`);

		await page.click('[data-testid="terminal-close-btn"]');
		await page.waitForFunction(
			() => document.querySelector('[data-testid="terminal-pane"]')?.getAttribute("data-terminal-phase") === "closed",
			{ timeout: 10_000 },
		);
		let terminated = false;
		for (let i = 0; i < 40; i++) {
			if (!isPidAlive(termPid)) {
				terminated = true;
				break;
			}
			await delay(50);
		}
		assert.ok(terminated, `explicit close must terminate OS process ${termPid}`);
		console.log(`[live-terminals] PASS termId=${termId} pid=${termPid} seq=${seqBefore}->${seqAfter}`);
	} finally {
		if (browser) await browser.close();
		serverProc.kill("SIGTERM");
		await delay(200);
		rmSync(tmpRoot, { recursive: true, force: true });
	}
}

await main();
