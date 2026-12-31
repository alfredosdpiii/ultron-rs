import assert from "node:assert/strict";
import crypto from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const DIST_DIR = path.join(WEB_ROOT, "dist");
const CHROMIUM_EXEC = process.env.CHROMIUM_EXEC || "/usr/bin/chromium";

const PINNED_LOCALES = ["en", "de", "es", "fr", "ja", "ko", "zh-Hans", "zh-Hant"];

const EXPECTED_HOME_HEADING = {
	en: "Home",
	de: "Startseite",
	es: "Inicio",
	fr: "Accueil",
	ja: "ホーム",
	ko: "홈",
	"zh-Hans": "首页",
	"zh-Hant": "首頁",
};

const EXPECTED_SHARE_DENIED = {
	en: "Access denied",
	de: "Zugriff verweigert",
	es: "Acceso denegado",
	fr: "Accès refusé",
	ja: "アクセス拒否",
	ko: "접근 거부됨",
	"zh-Hans": "拒绝访问",
	"zh-Hant": "拒絕存取",
};

const EXPECTED_DRAFT_LABEL = {
	en: "Message draft",
	de: "Nachrichtenentwurf",
	es: "Borrador de mensaje",
	fr: "Brouillon du message",
	ja: "メッセージ下書き",
	ko: "메시지 초안",
	"zh-Hans": "消息草稿",
	"zh-Hant": "訊息草稿",
};

const EXPECTED_PANE_TOKENS = {
	en: ["Message draft", "Folder:"],
	de: ["Nachrichtenentwurf", "Ordner:"],
	es: ["Borrador de mensaje", "Carpeta:"],
	fr: ["Brouillon du message", "Dossier :"],
	ja: ["メッセージ下書き", "フォルダ:"],
	ko: ["메시지 초안", "폴더:"],
	"zh-Hans": ["消息草稿", "文件夹："],
	"zh-Hant": ["訊息草稿", "資料夾："],
};

const EXPECTED_DIALOG_TITLE = {
	en: "Language preferences",
	de: "Spracheinstellungen",
	es: "Preferencias de idioma",
	fr: "Préférences de langue",
	ja: "言語設定",
	ko: "언어 환경설정",
	"zh-Hans": "语言偏好",
	"zh-Hant": "語言偏好",
};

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

function contentTypeFor(filePath) {
	if (filePath.endsWith(".html")) return "text/html; charset=utf-8";
	if (filePath.endsWith(".js") || filePath.endsWith(".mjs")) return "application/javascript; charset=utf-8";
	if (filePath.endsWith(".css")) return "text/css; charset=utf-8";
	if (filePath.endsWith(".json")) return "application/json; charset=utf-8";
	if (filePath.endsWith(".svg")) return "image/svg+xml";
	return "application/octet-stream";
}

function percentile(sorted, p) {
	if (sorted.length === 0) return 0;
	const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
	return Number(sorted[idx].toFixed(2));
}

function startStaticServer(port) {
	const indexHtml = readFileSync(path.join(DIST_DIR, "index.html"));
	const sockets = new Set();
	const server = http.createServer((req, res) => {
		const url = new URL(req.url || "/", `http://127.0.0.1:${port}`);
		if (url.pathname === "/_chord/web/base") {
			res.writeHead(200, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ baseHash: "i18n-e2e", pluginBundleHash: "i18n-e2e", generation: 1 }));
			return;
		}
		if (url.pathname === "/_ultron-roam/first-run/state") {
			res.writeHead(200, { "Content-Type": "application/json" });
			res.end(
				JSON.stringify({
					state: { role: "owner", completed: true, step: "done" },
					things: { offers: [], objects: [] },
				}),
			);
			return;
		}
		if (url.pathname === "/_ultron-roam/share/state") {
			res.writeHead(403, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ error: "forbidden", message: "Access denied for guest" }));
			return;
		}
		if (url.pathname === "/manifest.webmanifest") {
			res.writeHead(200, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ name: "Ultron Roam" }));
			return;
		}
		if (url.pathname === "/sw.js") {
			res.writeHead(200, { "Content-Type": "application/javascript; charset=utf-8" });
			res.end("self.addEventListener('install', () => self.skipWaiting());\n");
			return;
		}
		const relPath = url.pathname.replace(/^\/+/, "");
		const candidate = path.join(DIST_DIR, relPath);
		if (relPath && existsSync(candidate) && statSync(candidate).isFile()) {
			res.writeHead(200, { "Content-Type": contentTypeFor(candidate) });
			res.end(readFileSync(candidate));
			return;
		}
		res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
		res.end(indexHtml);
	});
	server.on("upgrade", (req, socket) => {
		const key = req.headers["sec-websocket-key"];
		if (!key || typeof key !== "string") {
			socket.destroy();
			return;
		}
		const accept = crypto
			.createHash("sha1")
			.update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
			.digest("base64");
		const protoHeader = typeof req.headers["sec-websocket-protocol"] === "string"
			? req.headers["sec-websocket-protocol"].split(",")[0]?.trim()
			: "";
		socket.write(
			"HTTP/1.1 101 Switching Protocols\r\n" +
				"Upgrade: websocket\r\n" +
				"Connection: Upgrade\r\n" +
				`Sec-WebSocket-Accept: ${accept}\r\n` +
				(protoHeader ? `Sec-WebSocket-Protocol: ${protoHeader}\r\n` : "") +
				"\r\n",
		);
		sockets.add(socket);
		socket.on("close", () => sockets.delete(socket));
		socket.on("error", () => sockets.delete(socket));
	});
	return new Promise((resolve) => {
		server.listen(port, "127.0.0.1", () =>
			resolve({
				close: () => {
					for (const s of sockets) s.destroy();
					server.close();
				},
			}),
		);
	});
}

async function selectLocaleAndWait(page, locale) {
	await page.selectOption('[data-testid="locale-selector"]', locale);
	await page.waitForFunction((expected) => document.documentElement.lang === expected, locale);
}

async function assertNoRawKeysOrClipping(page, viewportWidth, contextLabel) {
	const check = await page.evaluate((vw) => {
		const rawKeyRe = /\bpi\.(?:shell|page|frame|home|coding|share|files|composer|dialogs|settings|status|errors)\.[a-z0-9_.-]+/gi;
		const bodyText = document.body?.innerText || "";
		const rawMatches = [...bodyText.matchAll(rawKeyRe)].map((m) => m[0]);

		const clipped = [];
		const selectors = [
			'[data-testid="locale-selector"]',
			'[data-testid="open-locale-dialog-btn"]',
			"h1.roam-route-heading",
		];
		for (const sel of selectors) {
			const el = document.querySelector(sel);
			if (!el) continue;
			const rect = el.getBoundingClientRect();
			if (rect.width === 0 || rect.height === 0) continue;
			if (rect.right > vw + 2) {
				clipped.push({ sel, right: Math.round(rect.right), vw });
			}
		}
		return { rawMatches, clipped };
	}, viewportWidth);

	assert.deepEqual(check.rawMatches, [], `Raw i18n keys leaked at ${contextLabel}: ${JSON.stringify(check.rawMatches)}`);
	assert.deepEqual(check.clipped, [], `Primary controls clipped at ${contextLabel}: ${JSON.stringify(check.clipped)}`);
}

async function verifyViewportFlow(browser, baseUrl, viewport) {
	const isPhone = viewport.width <= 480;
	const context = await browser.newContext({ viewport });
	const page = await context.newPage();
	const errors = [];
	page.on("pageerror", (err) => errors.push(`pageerror: ${err.message}`));
	page.on("console", (msg) => {
		if (msg.type() === "error") {
			const txt = msg.text();
			if (!txt.includes("403") && !txt.includes("Failed to load resource")) {
				errors.push(`console.error: ${txt}`);
			}
		}
	});

	await page.goto(`${baseUrl}/`, { waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="home-view"]');
	await page.waitForSelector('[data-testid="locale-selector"]');

	for (const locale of PINNED_LOCALES) {
		await selectLocaleAndWait(page, locale);
		const homeHeading = (await page.locator('[data-testid="home-view"] h1').first().textContent())?.trim();
		assert.equal(homeHeading, EXPECTED_HOME_HEADING[locale], `Home heading mismatch for ${locale} (${viewport.name})`);
		await assertNoRawKeysOrClipping(page, viewport.width, `${viewport.name}/home/${locale}`);
	}

	await selectLocaleAndWait(page, "ja");
	await page.click('[data-testid="open-locale-dialog-btn"]');
	await page.waitForSelector('[data-testid="locale-dialog"]');
	assert.equal(
		(await page.locator('[data-testid="locale-dialog-title"]').textContent())?.trim(),
		EXPECTED_DIALOG_TITLE.ja,
	);
	await page.click('[data-testid="dialog-locale-de"]');
	assert.equal(
		(await page.locator('[data-testid="locale-dialog-title"]').textContent())?.trim(),
		EXPECTED_DIALOG_TITLE.de,
	);
	await page.click('[data-testid="close-locale-dialog-btn"]');
	await selectLocaleAndWait(page, "en");

	const codingNav = isPhone ? '[data-testid="phone-rail-coding"]' : '[data-testid="sidebar-coding"]';
	await page.click(codingNav);
	await page.waitForSelector('[data-testid="coding-workspace"]');
	await page.waitForSelector('[data-testid="coding-draft-input"]');

	const draftText = `Keep this draft across all 8 locales (${viewport.name})`;
	await page.fill('[data-testid="coding-draft-input"]', draftText);

	for (const locale of PINNED_LOCALES) {
		await selectLocaleAndWait(page, locale);
		const currentDraft = await page.inputValue('[data-testid="coding-draft-input"]');
		assert.equal(currentDraft, draftText, `Draft lost when switching to ${locale} (${viewport.name})`);
		const draftLabel = (await page.locator(".roam-coding-draft span").first().textContent())?.trim();
		assert.equal(draftLabel, EXPECTED_DRAFT_LABEL[locale], `Draft label mismatch for ${locale} (${viewport.name})`);
		await assertNoRawKeysOrClipping(page, viewport.width, `${viewport.name}/coding/${locale}`);
	}

	await page.keyboard.press("Tab");

	const shareNav = isPhone ? '[data-testid="phone-rail-share"]' : '[data-testid="sidebar-share"]';
	await page.click(shareNav);
	await page.waitForSelector('[data-testid="share-access-denied"]');

	for (const locale of PINNED_LOCALES) {
		await selectLocaleAndWait(page, locale);
		const shareHeading = (await page.locator('[data-testid="share-access-denied"] h1').first().textContent())?.trim();
		assert.equal(shareHeading, EXPECTED_SHARE_DENIED[locale], `Share heading mismatch for ${locale} (${viewport.name})`);
		await assertNoRawKeysOrClipping(page, viewport.width, `${viewport.name}/share/${locale}`);
	}

	if (isPhone) {
		await page.goBack();
		await page.waitForSelector('[data-testid="coding-workspace"]');
	}

	assert.deepEqual(errors, [], `Console/page errors on ${viewport.name}: ${JSON.stringify(errors)}`);
	await context.close();
}

async function measureSwitchInPage(page, loc, expected, idx) {
	return page.evaluate(
		({ targetLocale, expectedLabel, runIdx }) =>
			new Promise((resolve) => {
				const startMark = `i18n:switch:start:${runIdx}`;
				const endMark = `i18n:switch:end:${runIdx}`;
				performance.mark(startMark);
				window.__ROAM_I18N__.setLocale(targetLocale);
				requestAnimationFrame(() => {
					requestAnimationFrame(() => {
						const surfaces = [...document.querySelectorAll(".roam-pane-surface")];
						const allUpdated =
							surfaces.length >= 8 &&
							surfaces.every((el) => {
								const txt = el.textContent || "";
								return expectedLabel.some((tok) => txt.includes(tok));
							});
						performance.mark(endMark);
						const measure = performance.measure(`i18n:switch:${runIdx}`, startMark, endMark);
						resolve({ duration: measure.duration, allUpdated, labelCount: surfaces.length });
					});
				});
			}),
		{ targetLocale: loc, expectedLabel: expected, runIdx: idx },
	);
}

async function measureEightPaneWarmLocaleSwitch(browser, baseUrl) {
	const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
	const page = await context.newPage();
	await page.goto(`${baseUrl}/coding`, { waitUntil: "networkidle" });
	await page.waitForSelector('[data-testid="coding-workspace"]');

	for (let i = 0; i < 7; i++) {
		const splitBtns = page.locator('[data-testid^="pane-split-h-"]');
		const count = await splitBtns.count();
		if (count === 0) break;
		await splitBtns.nth(i % count).click();
	}

	const paneCount = await page.locator('[data-testid^="pane-leaf-"]').count();
	assert.ok(paneCount >= 8, `Expected >= 8 mounted panes for perf benchmark, got ${paneCount}`);

	await selectLocaleAndWait(page, "de");
	await selectLocaleAndWait(page, "en");

	const samples = [];
	const sequence = ["de", "es", "fr", "ja", "ko", "zh-Hans", "zh-Hant", "en", "de", "ja", "fr", "en"];
	for (let i = 0; i < sequence.length; i++) {
		const target = sequence[i];
		const res = await measureSwitchInPage(page, target, EXPECTED_PANE_TOKENS[target], i);
		assert.equal(res.allUpdated, true, `All ${res.labelCount} panes did not update to ${target}`);
		samples.push(res.duration);
	}

	const sorted = [...samples].sort((a, b) => a - b);
	const p50 = percentile(sorted, 50);
	const p95 = percentile(sorted, 95);
	const max = percentile(sorted, 100);
	console.log(
		`[live-i18n] 8-pane warm locale-switch latency (${samples.length} switches, ${paneCount} panes): p50=${p50}ms p95=${p95}ms max=${max}ms`,
	);
	assert.ok(p95 <= 400, `Warm locale-switch p95 ${p95}ms exceeded 400ms cap`);
	await context.close();
}

assert.ok(existsSync(path.join(DIST_DIR, "index.html")), "dist/index.html missing; run npm run build first");

const port = await pickFreePort();
const server = await startStaticServer(port);
const baseUrl = `http://127.0.0.1:${port}`;
const browser = await chromium.launch({
	executablePath: CHROMIUM_EXEC,
	headless: true,
	args: ["--no-sandbox", "--disable-gpu"],
});

try {
	await verifyViewportFlow(browser, baseUrl, { name: "desktop-1280x800", width: 1280, height: 800 });
	await verifyViewportFlow(browser, baseUrl, { name: "phone-390x844", width: 390, height: 844 });
	await measureEightPaneWarmLocaleSwitch(browser, baseUrl);
	console.log("[live-i18n] ALL DESKTOP, PHONE, AND 8-PANE PERF CHECKS PASSED");
} finally {
	await browser.close();
	server.close();
}
