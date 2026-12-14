import { describe, it, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { explore } from "./explore.mjs";

const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
const SAFE_BASENAME_RE = /^[a-z0-9][a-z0-9._-]*\.png$/;

const tempDirs = [];
const activeServers = [];

function makeTempDir(prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function findNodeModulesDir() {
  const explicit = [
    process.env.ULTRON_UI_TOOLS_NODE_MODULES,
    process.env.ULTRON_UI_TOOLS_DIR ? path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules") : null,
  ].filter(Boolean);
  for (const candidate of explicit) {
    if (fs.existsSync(path.join(candidate, "flashwright"))) {
      return candidate;
    }
  }
  let cursor = path.dirname(fileURLToPath(import.meta.url));
  for (let depth = 0; depth < 8; depth += 1) {
    const candidate = path.join(cursor, "node_modules");
    if (fs.existsSync(path.join(candidate, "flashwright"))) {
      return candidate;
    }
    const parent = path.dirname(cursor);
    if (parent === cursor) {
      break;
    }
    cursor = parent;
  }
  throw new Error("Could not locate node_modules containing flashwright");
}

function buildSpaStyles() {
  return [
    "body { font-family: sans-serif; margin: 0; padding: 20px; }",
    ".card { background: white; border: 1px solid #cbd5e1; padding: 16px; }",
    '[role="dialog"] { position: fixed; top: 40px; left: 40px; padding: 20px; }',
    '[role="menu"] { background: #fff; border: 1px solid #475569; padding: 8px; }',
  ].join("\n");
}

function buildPatientScriptLines() {
  return [
    '  if (pathname.startsWith("/patients/")) {',
    '    const patientId = pathname.split("/")[2];',
    '    const detail = await fetch("/api/patients/" + patientId).then((r) => r.json());',
    '    const title = detail.name || patientId;',
    '    root.innerHTML = [',
    '      \'<main class="card"><h1>Patient \' + title + "</h1>",',
    '      "<p>ID: " + patientId + " | User: " + userName + "</p>",',
    '      \'<div role="tablist">\',',
    '      \'<button role="tab" aria-selected="true" id="tab-overview">Overview</button>\',',
    '      \'<button role="tab" aria-selected="false" id="tab-billing">Billing</button>\',',
    '      "</div>",',
    '      \'<section id="tab-panel">Overview panel</section>\',',
    '      \'<button type="button" id="open-dialog" aria-haspopup="dialog">Notes</button>\',',
    '      \'<button type="button" id="open-menu" aria-haspopup="menu">Actions</button>\',',
    '      \'<button type="button" id="delete-btn">Delete Patient</button>\',',
    '      \'<form id="edit-form"><button type="submit">Save Changes</button></form>\',',
    '      \'<div id="overlay-host"></div></main>\',',
    '    ].join("");',
    '    document.getElementById("tab-billing").addEventListener("click", (ev) => {',
    '      document.getElementById("tab-overview").setAttribute("aria-selected", "false");',
    '      ev.currentTarget.setAttribute("aria-selected", "true");',
    '      document.getElementById("tab-panel").textContent = "Billing rows loaded";',
    "    });",
    '    document.getElementById("open-dialog").addEventListener("click", () => {',
    '      const host = document.getElementById("overlay-host");',
    '      host.innerHTML = \'<div role="dialog" aria-modal="true"><h2>Notes</h2></div>\';',
    "    });",
    '    document.getElementById("open-menu").addEventListener("click", () => {',
    '      const host = document.getElementById("overlay-host");',
    '      host.innerHTML = \'<div role="menu"><button type="button">History</button></div>\';',
    "    });",
    '    document.getElementById("delete-btn").addEventListener("click", () => {',
    '      fetch("/api/destructive-should-not-happen", { method: "DELETE" });',
    "    });",
    '    document.getElementById("edit-form").addEventListener("submit", (ev) => {',
    "      ev.preventDefault();",
    '      fetch("/api/form-submit-should-not-happen", { method: "POST" });',
    "    });",
    "    return;",
    "  }",
  ];
}

function buildSpaScript() {
  return [
    "async function render() {",
    '  const root = document.getElementById("root");',
    "  const pathname = window.location.pathname;",
    '  if (pathname === "/old-home") {',
    '    window.history.replaceState({}, "", "/");',
    "    return render();",
    "  }",
    '  if (pathname === "/protected-redirect") {',
    '    window.history.replaceState({}, "", "/login");',
    "    return render();",
    "  }",
    '  if (pathname === "/blank") { root.innerHTML = ""; return; }',
    '  if (pathname === "/stuck-loading") {',
    '    root.innerHTML = \'<div role="progressbar" aria-busy="true">Loading...</div>\';',
    "    return;",
    "  }",
    '  if (pathname === "/broken") {',
    '    const errMsg = "Unexpected Application Error: Bearer sk-live-secret-token-999";',
    '    root.innerHTML = \'<div class="error">\' + errMsg + "</div>";',
    '    queueMicrotask(() => { throw new Error(errMsg); });',
    "    return;",
    "  }",
    '  if (pathname === "/login" || pathname === "/signin" || pathname === "/auth-wall") {',
    '    root.innerHTML = [',
    '      \'<main class="card"><h1>Sign in</h1><form>\',',
    '      \'<input type="email" name="email" /><input type="password" name="pw" />\',',
    '      \'<button type="submit">Log in</button></form></main>\',',
    '    ].join("");',
    "    return;",
    "  }",
    '  const meRes = await fetch("/api/me").then((r) => r.json());',
    '  const extUrl = "https://external-backend.invalid/v1/items";',
    '  const extRes = await fetch(extUrl).then((r) => r.json());',
    '  const userName = meRes?.user?.name || meRes?.clinicName || "Unknown";',
    '  const extLabel = extRes?.label || extRes?.items?.[0]?.name || "Mocked";',
    ...buildPatientScriptLines(),
    '  if (pathname === "/sign/synthetic-token") {',
    '    await fetch("/api/consent-signing/synthetic-token").then((r) => r.json());',
    "    root.innerHTML = [",
    '      \'<main class="card"><div data-slot="card-title">Consent link unavailable</div>\',',
    '      "<p>This consent link is invalid, expired, or already used.</p></main>",',
    '    ].join("");',
    "    return;",
    "  }",
    '  if (pathname === "/book") {',
    '    await fetch("/api/public/booking/availability?date=2026-12-14").then((r) => r.json());',
    "    root.innerHTML = [",
    '      \'<main class="card"><h1>Request an appointment</h1>\',',
    '      \'<form><input name="first_name" /><input name="phone" />\',',
    '      "<p>Available times could not be loaded.</p></form></main>",',
    '    ].join("");',
    "    return;",
    "  }",
    '  if (pathname === "/reports") {',
    '    root.innerHTML = \'<main class="card"><h1>Reports</h1><p>\' + userName + "</p></main>";',
    "    return;",
    "  }",
    '  root.innerHTML = [',
    '    \'<main class="card"><nav><a href="/reports">Reports</a></nav>\',',
    '    "<h1>Dashboard Home</h1>",',
    '    "<p>User: " + userName + " | External: " + extLabel + "</p></main>",',
    '  ].join("");',
    "}",
    'window.addEventListener("keydown", (ev) => {',
    '  if (ev.key !== "Escape") return;',
    '  const host = document.getElementById("overlay-host");',
    '  if (host) host.innerHTML = "";',
    "});",
    "render();",
  ].join("\n");
}

function buildSpaHtml() {
  return [
    "<!doctype html>",
    '<html lang="en"><head><meta charset="utf-8" />',
    '<meta name="viewport" content="width=device-width, initial-scale=1" />',
    "<title>Coverage Fixture App</title>",
    `<style>${buildSpaStyles()}</style></head><body>`,
    '<div id="root"></div>',
    `<script>${buildSpaScript()}</script></body></html>`,
  ].join("\n");
}

async function startFixtureServer() {
  const apiHits = [];
  const html = buildSpaHtml();

  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url, "http://127.0.0.1");
    if (reqUrl.pathname.startsWith("/api/")) {
      apiHits.push(`${req.method} ${reqUrl.pathname}`);
      res.writeHead(500, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "real backend should never be called" }));
      return;
    }

    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(html);
  });

  await new Promise((resolve) => {
    server.listen(0, "127.0.0.1", resolve);
  });
  activeServers.push(server);

  const { port } = server.address();
  return { baseUrl: `http://127.0.0.1:${port}`, apiHits };
}

function createFixtureRepo() {
  const root = makeTempDir("explore-repo-");
  const routerPath = path.join(root, "src", "router.tsx");
  fs.mkdirSync(path.dirname(routerPath), { recursive: true });

  const routerSource = [
    'import { createBrowserRouter, Navigate } from "react-router-dom";',
    "export const router = createBrowserRouter([",
    '  { path: "/", element: <Dashboard /> },',
    '  { path: "/patients/:patientId", element: <PatientDetail /> },',
    '  { path: "/old-home", element: <Navigate to="/" /> },',
    '  { path: "/protected-redirect", element: <ProtectedPage /> },',
    '  { path: "/stuck-loading", element: <LoadingPage /> },',
    '  { path: "/blank", element: <BlankPage /> },',
    '  { path: "/broken", element: <BrokenPage /> },',
    '  { path: "/login", element: <LoginPage /> },',
    '  { path: "/signin", element: <SigninPage /> },',
    '  { path: "/auth-wall", element: <AuthWallPage /> },',
    '  { path: "*", element: <Navigate to="/" /> },',
    "]);",
  ].join("\n");

  fs.writeFileSync(routerPath, routerSource, "utf8");
  return root;
}

function stageOpenmouthFixture() {
  const root = makeTempDir("explore-openmouth-repo-");
  const routerPath = path.join(root, "src", "router.tsx");
  fs.mkdirSync(path.dirname(routerPath), { recursive: true });

  fs.writeFileSync(
    routerPath,
    [
      'import { createBrowserRouter } from "react-router-dom";',
      "export const router = createBrowserRouter([",
      '  { path: "/", element: <Home /> },',
      '  { path: "/patients/:patientId", element: <Patient /> },',
      '  { path: "/sign/:token", element: <ConsentSign /> },',
      '  { path: "/book", element: <PublicBooking /> },',
      "]);",
    ].join("\n"),
    "utf8",
  );

  const stageDir = makeTempDir("explore-openmouth-stage-");
  const coverageDir = path.join(stageDir, "coverage");
  fs.mkdirSync(coverageDir, { recursive: true });
  fs.symlinkSync(findNodeModulesDir(), path.join(stageDir, "node_modules"), "dir");

  const srcDir = path.dirname(fileURLToPath(import.meta.url));
  fs.copyFileSync(path.join(srcDir, "routes.mjs"), path.join(coverageDir, "routes.mjs"));
  fs.copyFileSync(path.join(srcDir, "explore.mjs"), path.join(coverageDir, "explore.mjs"));

  const mockOpenmouth = [
    "export function createOpenmouth() {",
    "  return {",
    '    params: { patientId: "pat-openmouth-77", token: "synthetic-token" },',
    "    scenarios: [",
    "      {",
    '        name: "patient-notes-dialog",',
    "        once: true,",
    '        match: (routePath) => routePath.startsWith("/patients/"),',
    "        async run({ page, capture }) {",
    '          await page.locator("#open-dialog").click();',
    '          await page.locator(\'[role="dialog"]\').waitFor({ state: "visible" });',
    '          await capture("scenario-notes-dialog");',
    "        },",
    "      },",
    "    ],",
    "    respond(method, pathname, body) {",
    '      const clean = pathname.split("?")[0];',
    '      if (clean === "/api/me") {',
    '        return { status: 200, json: { clinicName: "Synthetic Openmouth Clinic" } };',
    "      }",
    '      if (clean === "/api/patients/pat-openmouth-77") {',
    '        return { status: 200, json: { id: "pat-openmouth-77", name: "Ada Fixture" } };',
    "      }",
    '      if (clean === "/api/consent-signing/synthetic-token" || clean === "/api/public/booking/availability") {',
    '        return { status: 501, json: { error: "not_implemented" } };',
    "      }",
    '      return { status: 200, json: { label: "Openmouth External", method, pathname, body } };',
    "    },",
    "  };",
    "}",
  ].join("\n");
  fs.writeFileSync(path.join(coverageDir, "openmouth.mjs"), mockOpenmouth, "utf8");

  return { root, stagedExploreUrl: pathToFileURL(path.join(coverageDir, "explore.mjs")).href };
}

function assertValidPngImages(routes, outDir) {
  for (const route of routes) {
    assert.equal(
      ["captured", "redirected", "failed", "skipped"].includes(route.status),
      true,
    );
    for (const state of route.states) {
      assert.match(state.image, SAFE_BASENAME_RE);
      const fullPath = path.join(outDir, state.image);
      assert.equal(fs.existsSync(fullPath), true);
      const bytes = fs.readFileSync(fullPath);
      assert.equal(bytes.length > 100, true);
      assert.deepEqual(bytes.subarray(0, 4), PNG_MAGIC);
    }
  }
}

after(async () => {
  for (const server of activeServers) {
    await new Promise((resolve) => {
      server.close(resolve);
    });
  }
  for (const dir of tempDirs) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

describe("explore with Flashwright and generic profile", () => {
  it("captures valid UI states, blocks real APIs, and rejects invalid screens", async () => {
    const { baseUrl, apiHits } = await startFixtureServer();
    const root = createFixtureRepo();
    const out = makeTempDir("explore-out-");

    const report = await explore({ root, baseUrl, out, profile: "generic" });

    assert.equal(report.version, 1);
    assert.equal(report.engine, "flashwright");
    assert.equal(report.profile, "generic");
    assert.equal(report.scope, "working-copy");
    assert.equal(Number.isNaN(Date.parse(report.startedAt)), false);
    assert.deepEqual(apiHits, []);

    const byPath = new Map(report.routes.map((entry) => [entry.path, entry]));

    const home = byPath.get("/");
    assert.equal(home?.status, "captured");
    assert.equal(home.states.some((s) => s.name === "desktop"), true);
    assert.equal(home.states.some((s) => s.name === "mobile"), true);

    const patient = byPath.get("/patients/1");
    assert.equal(patient?.status, "captured");
    const stateNames = patient.states.map((s) => s.name);
    assert.equal(stateNames.includes("desktop"), true);
    assert.equal(stateNames.includes("mobile"), true);
    assert.equal(stateNames.some((n) => n.startsWith("tab:")), true);
    assert.equal(stateNames.some((n) => n.startsWith("dialog:")), true);
    assert.equal(stateNames.some((n) => n.startsWith("menu:")), true);

    const reportsRoute = byPath.get("/reports");
    assert.equal(reportsRoute?.status, "captured");
    assert.equal(reportsRoute?.source, "discovered:link");

    assert.equal(byPath.get("/old-home")?.status, "redirected");
    assert.deepEqual(byPath.get("/old-home")?.states, []);
    assert.equal(byPath.get("/protected-redirect")?.status, "redirected");
    assert.deepEqual(byPath.get("/protected-redirect")?.states, []);
    assert.equal(byPath.get("/stuck-loading")?.status, "failed");
    assert.deepEqual(byPath.get("/stuck-loading")?.states, []);
    assert.equal(byPath.get("/blank")?.status, "failed");
    assert.deepEqual(byPath.get("/blank")?.states, []);
    assert.equal(byPath.get("/broken")?.status, "failed");
    assert.deepEqual(byPath.get("/broken")?.states, []);
    assert.equal(byPath.get("/auth-wall")?.status, "failed");
    assert.deepEqual(byPath.get("/auth-wall")?.states, []);

    const loginStatuses = [byPath.get("/login")?.status, byPath.get("/signin")?.status];
    assert.equal(loginStatuses.filter((status) => status === "captured").length <= 1, true);
    assert.equal(byPath.get("/signin")?.status, "skipped");

    const serialized = JSON.stringify(report);
    assert.equal(serialized.includes("sk-live-secret-token-999"), false);
    assert.equal(report.gaps.some((gap) => /destructive|submit/i.test(gap)), true);
    assertValidPngImages(report.routes, out);
  });

  it("enforces route and screenshot budgets and records skipped gaps", async () => {
    const { baseUrl } = await startFixtureServer();
    const root = createFixtureRepo();
    const out = makeTempDir("explore-budget-out-");

    const report = await explore({
      root,
      baseUrl,
      out,
      profile: "generic",
      maxRoutes: 2,
      maxScreenshots: 3,
      seed: 42,
    });

    const totalShots = report.routes.reduce((sum, route) => sum + route.states.length, 0);
    assert.equal(totalShots <= 3, true);
    assert.equal(report.routes.some((route) => route.status === "skipped"), true);
    assert.equal(report.gaps.some((gap) => /budget/i.test(gap)), true);
  });

  it("loads ./openmouth.mjs contract when profile is openmouth", async () => {
    const { baseUrl, apiHits } = await startFixtureServer();
    const { root, stagedExploreUrl } = stageOpenmouthFixture();
    const stagedExplore = await import(stagedExploreUrl);
    const out = makeTempDir("explore-openmouth-out-");

    const report = await stagedExplore.explore({
      root,
      baseUrl,
      out,
      profile: "openmouth",
    });

    assert.equal(report.profile, "openmouth");
    assert.equal(report.engine, "flashwright");
    assert.deepEqual(apiHits, []);
    const patient = report.routes.find((entry) => entry.path === "/patients/pat-openmouth-77");
    assert.equal(patient?.status, "captured");
    assert.equal(
      patient.states.some((state) => state.name === "scenario-notes-dialog"),
      true,
      "profile scenario state must be captured",
    );

    const signRoute = report.routes.find((entry) => entry.path === "/sign/synthetic-token");
    assert.equal(signRoute?.status, "failed");
    assert.match(signRoute.reason, /unavailable.*501/i);
    assert.equal(signRoute.states.length, 1);
    assert.equal(signRoute.states[0].name, "unavailable");

    const bookRoute = report.routes.find((entry) => entry.path === "/book");
    assert.equal(bookRoute?.status, "captured");
    assert.match(bookRoute.reason, /partial.*501/i);
    assert.equal(
      report.gaps.some((gap) => /partial route \/book.*501/i.test(gap)),
      true,
      "partial 501 route must be recorded in gaps",
    );
    assertValidPngImages(report.routes, out);
  });

  it("rejects unknown profile names explicitly", async () => {
    const out = makeTempDir("explore-bad-profile-");
    await assert.rejects(
      () =>
        explore({
          root: out,
          baseUrl: "http://127.0.0.1:1",
          out,
          profile: "nonexistent-profile",
        }),
      /profile/i,
    );
  });
});
