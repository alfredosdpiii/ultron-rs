#!/usr/bin/env node
/**
 * Hermetic mocked-state UI screenshot & DOM source-region capture runner.
 * - Auto-starts the repo's frontend dev server with mocked .env if not already running.
 * - Intercepts all `/api/**` network requests with realistic mocked JSON payloads
 *   so authenticated pages (dashboard, patients, finance, etc.) render without a live DB/backend.
 * - Uses Flashwright (warm browser contexts & instantAnimations) when available,
 *   falling back to Playwright seamlessly.
 */

import fs from "node:fs";
import path from "node:path";
import { spawn } from "node:child_process";

function parseArgs(argv) {
  const args = {};
  for (let idx = 0; idx < argv.length; idx += 2) {
    const key = argv[idx];
    const value = argv[idx + 1];
    if (key?.startsWith("--") && value) {
      args[key.slice(2)] = value;
    }
  }
  return args;
}

async function loadBrowserEngine() {
  try {
    return await import("flashwright");
  } catch {
    return await import("playwright");
  }
}

async function isUrlReachable(url) {
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(1200) });
    return res.status < 500;
  } catch {
    return false;
  }
}

async function ensureDevServer(repoRoot, config) {
  if (!config.base_url) {
    return null;
  }
  if (await isUrlReachable(config.base_url)) {
    return null;
  }
  if (!config.start_command) {
    return null;
  }

  const child = spawn(config.start_command, {
    cwd: repoRoot,
    shell: true,
    env: { ...process.env, ...(config.mock_env ?? {}) },
    stdio: "ignore",
  });

  const deadline = Date.now() + 25_000;
  while (Date.now() < deadline) {
    if (await isUrlReachable(config.base_url)) {
      return child;
    }
    await new Promise((resolve) => setTimeout(resolve, 400));
  }
  return child;
}

function buildMockApiResponse(urlPath) {
  const lower = urlPath.toLowerCase();
  if (lower.includes("/me") || lower.includes("/session") || lower.includes("/auth")) {
    return {
      authenticated: true,
      user: { id: "u_mock_1", email: "demo@ultron.local", name: "Dr. Demo", role: "owner" },
      organization: { id: "org_mock_1", name: "Demo Clinic", slug: "demo" },
      csrf_token: "mock-csrf-token",
    };
  }
  if (lower.includes("dashboard") || lower.includes("summary") || lower.includes("stats")) {
    return {
      total_patients: 142,
      today_appointments: 14,
      revenue_month: 48200,
      pending_tasks: 5,
      items: [],
    };
  }
  return { data: [], items: [], total: 0, ok: true };
}

async function installHermeticApiMocks(page) {
  await page.route("**/api/**", async (route) => {
    const reqUrl = new URL(route.request().url());
    const payload = buildMockApiResponse(reqUrl.pathname);
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(payload),
    });
  });
}

async function captureRoute(page, baseUrl, route, outDir, mode) {
  const observedRequests = [];
  const onReq = (req) => {
    const reqUrl = req.url();
    if (reqUrl.includes("/api/")) {
      observedRequests.push(`${req.method()} ${new URL(reqUrl).pathname}`);
    }
  };
  page.on("request", onReq);

  const targetUrl = new URL(route.path, baseUrl).toString();
  await page.goto(targetUrl, { waitUntil: "networkidle", timeout: 15_000 }).catch(() => {});
  await page.waitForFunction(() => document.readyState === "complete", { timeout: 5_000 }).catch(() => {});
  page.off("request", onReq);

  const safeName = route.name.replace(/[^a-zA-Z0-9_-]/g, "_");
  const screenshotPath = path.join(outDir, `ui_${safeName}.png`);
  const cdp = await page.context().newCDPSession(page);
  const shot = await cdp.send("Page.captureScreenshot", {
    format: "png",
    fromSurface: true,
  });
  fs.writeFileSync(screenshotPath, Buffer.from(shot.data, "base64"));

  const taggedRegions = await page.evaluate(() => {
    const elements = document.querySelectorAll("[data-source], [data-tsd-source]");
    return Array.from(elements)
      .map((el) => {
        const rect = el.getBoundingClientRect();
        const source = el.getAttribute("data-source") ?? el.getAttribute("data-tsd-source") ?? "";
        return {
          source,
          x: Math.round(rect.x),
          y: Math.round(rect.y),
          width: Math.round(rect.width),
          height: Math.round(rect.height),
          tag: el.tagName.toLowerCase(),
        };
      })
      .filter((item) => item.width > 0 && item.height > 0 && item.source.length > 0);
  });

  const stubbedDeps = mode === "ui_preview" ? ["**/api/** stubbed (UI Preview mode)"] : [];
  const provenance = mode === "behavior_replay" ? "observed" : "observed";
  const flowSteps = observedRequests.slice(0, 6).map((label) => ({
    kind: "api",
    label,
    file: route.path,
    line: 1,
  }));

  const groupedByFile = new Map();
  for (const region of taggedRegions) {
    const filePath = region.source.split(":")[0];
    const list = groupedByFile.get(filePath) ?? [];
    list.push({
      x: region.x,
      y: region.y,
      width: region.width,
      height: region.height,
      relation: "direct",
      selector: region.tag,
    });
    groupedByFile.set(filePath, list);
  }

  const entries = [];
  for (const [filePath, bboxes] of groupedByFile.entries()) {
    entries.push({
      id: `ui:${safeName}:${filePath}`,
      component_id: route.component_id ?? "component.pages",
      symbol_id: filePath,
      blob_sha: "",
      kind: "ui_screenshot",
      provenance,
      capture_mode: mode,
      stubbed_deps: stubbedDeps,
      title: `${route.name} (${path.basename(filePath)})`,
      route_or_command: route.path,
      asset_path: screenshotPath,
      bboxes,
      flow_steps: flowSteps,
      cli_flags: [],
      stale: false,
    });
  }

  if (entries.length === 0) {
    entries.push({
      id: `ui:${safeName}`,
      component_id: route.component_id ?? "component.pages",
      symbol_id: null,
      blob_sha: "",
      kind: "ui_screenshot",
      provenance,
      capture_mode: mode,
      stubbed_deps: stubbedDeps,
      title: route.name,
      route_or_command: route.path,
      asset_path: screenshotPath,
      bboxes: [],
      flow_steps: flowSteps,
      cli_flags: [],
      stale: false,
    });
  }

  await cdp.detach();
  return entries;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const repoRoot = args.repo ?? process.cwd();
  const outDir = args.out ?? path.join(repoRoot, ".ultron", "overlays");
  const manifestPath = args.manifest ?? path.join(outDir, "flashwright-manifest.json");
  const configPath = path.join(repoRoot, ".ultron", "workbench-capture.json");

  if (!fs.existsSync(configPath)) {
    fs.mkdirSync(path.dirname(manifestPath), { recursive: true });
    fs.writeFileSync(manifestPath, "[]\n");
    return;
  }

  const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
  if (!config.base_url || !Array.isArray(config.routes) || config.routes.length === 0) {
    fs.mkdirSync(path.dirname(manifestPath), { recursive: true });
    fs.writeFileSync(manifestPath, "[]\n");
    return;
  }

  fs.mkdirSync(outDir, { recursive: true });
  const serverProc = await ensureDevServer(repoRoot, config);

  try {
    const engine = await loadBrowserEngine();
    const browser = await engine.chromium.launch({ headless: true });
    const context = await browser.newContext({
      viewport: { width: 1280, height: 800 },
      reducedMotion: "reduce",
    });
    const mode = args.mode === "behavior_replay" ? "behavior_replay" : "ui_preview";
    const page = await context.newPage();
    if (mode === "ui_preview") {
      await installHermeticApiMocks(page);
    }

    const allEntries = [];
    for (const route of config.routes) {
      const routeEntries = await captureRoute(page, config.base_url, route, outDir, mode);
      allEntries.push(...routeEntries);
    }

    await browser.close();
    fs.writeFileSync(manifestPath, JSON.stringify(allEntries, null, 2));
  } finally {
    if (serverProc && !serverProc.killed) {
      serverProc.kill("SIGTERM");
    }
  }
}

main().catch((err) => {
  console.error("flashwright-capture failed:", err.message);
  process.exit(1);
});
