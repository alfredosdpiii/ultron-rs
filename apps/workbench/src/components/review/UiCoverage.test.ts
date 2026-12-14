import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import path from "node:path";
import { fileURLToPath } from "node:url";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer, type ViteDevServer } from "vite";

const here = path.dirname(fileURLToPath(import.meta.url));
const workbenchRoot = path.resolve(here, "../../..");

type UiCoverageModule = typeof import("./UiCoverage.tsx");
type ReviewWorkspaceModule = typeof import("./ReviewWorkspace.tsx");

let viteServer: ViteDevServer;
let uiCoverage: UiCoverageModule;
let reviewWorkspace: ReviewWorkspaceModule;

before(async () => {
  viteServer = await createServer({
    root: workbenchRoot,
    configFile: false,
    logLevel: "silent",
    optimizeDeps: { noDiscovery: true, include: [] },
    server: { middlewareMode: true, watch: null },
    appType: "custom",
  });
  uiCoverage = (await viteServer.ssrLoadModule(
    "/src/components/review/UiCoverage.tsx",
  )) as UiCoverageModule;
  reviewWorkspace = (await viteServer.ssrLoadModule(
    "/src/components/review/ReviewWorkspace.tsx",
  )) as ReviewWorkspaceModule;
});

after(async () => {
  if (viteServer) {
    await viteServer.close();
  }
});

function sampleReport(overrides: Record<string, unknown> = {}) {
  return {
    version: 1,
    engine: "flashwright" as const,
    profile: "openmouth" as const,
    scope: "working-copy" as const,
    startedAt: "2026-12-13T00:45:00Z",
    repoPath: "/fixtures/img-dental-dashboard",
    repoName: "img-dental-dashboard",
    repoIdentity: "img-dental-dashboard@abcdef123456",
    sourceFingerprint: "1122334455667788",
    currentSourceFingerprint: "1122334455667788",
    workingCopyChanged: false,
    routes: [
      {
        path: "/",
        source: "src/pages/Dashboard.tsx",
        status: "captured" as const,
        reason: "",
        states: [
          { name: "default", image: "/private/runs/1/dashboard_default.png" },
          { name: "filters-open", image: "/private/runs/1/dashboard_filters.png" },
        ],
      },
      {
        path: "/patients/:id",
        source: "src/pages/PatientDetail.tsx",
        status: "redirected" as const,
        reason: "Redirected to /patients when fixture id missing",
        states: [{ name: "redirect", image: "/private/runs/1/patients_redirect.png" }],
      },
      {
        path: "/billing",
        source: "src/pages/Billing.tsx",
        status: "failed" as const,
        reason: "Unhandled error rendering invoice table",
        states: [],
      },
      {
        path: "/admin/audit",
        source: "src/pages/Audit.tsx",
        status: "skipped" as const,
        reason: "Requires destructive confirmation",
        states: [],
      },
    ],
    gaps: [
      "Route /billing failed with runtime error during isolated render",
      "Dynamic route /patients/:id redirected without fixture match",
    ],
    ...overrides,
  };
}

function withFakeWindow(tauri: boolean, fn: () => void) {
  const globalObj = globalThis as Record<string, unknown>;
  const prevWindow = globalObj.window;
  const fakeWindow = Object.create(null) as Record<string, unknown>;
  if (tauri) {
    fakeWindow.__TAURI_INTERNALS__ = Object.create(null);
  }
  globalObj.window = fakeWindow;
  try {
    fn();
  } finally {
    if (prevWindow === undefined) {
      delete globalObj.window;
    } else {
      globalObj.window = prevWindow;
    }
  }
}

test("summarizeUiCoverage counts every route status, screenshots, and gaps", () => {
  const summary = uiCoverage.summarizeUiCoverage(sampleReport());
  assert.deepEqual(summary, {
    totalRoutes: 4,
    captured: 1,
    redirected: 1,
    failed: 1,
    skipped: 1,
    totalScreenshots: 3,
    totalGaps: 2,
  });
});

test("filterCoverageRoutes filters by status and search text across path, source, reason, and states", () => {
  const routes = sampleReport().routes;
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "all", "").length, 4);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "captured", "").length, 1);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "failed", "").length, 1);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "all", "invoice").length, 1);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "all", "filters-open").length, 1);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "skipped", "destructive").length, 1);
  assert.equal(uiCoverage.filterCoverageRoutes(routes, "captured", "billing").length, 0);
});

test("flattenCoverageScreenshots preserves deterministic order and lightbox zoom clamps safely", () => {
  const shots = uiCoverage.flattenCoverageScreenshots(sampleReport().routes);
  assert.equal(shots.length, 3);
  assert.equal(shots[0].routePath, "/");
  assert.equal(shots[0].stateName, "default");
  assert.equal(shots[1].stateName, "filters-open");
  assert.equal(shots[2].routePath, "/patients/:id");

  assert.equal(uiCoverage.clampGalleryZoom(10), 50);
  assert.equal(uiCoverage.clampGalleryZoom(999), 300);
  assert.equal(uiCoverage.clampGalleryZoom(Number.NaN), 100);
  assert.equal(uiCoverage.stepGalleryZoom(100, "in"), 125);
  assert.equal(uiCoverage.stepGalleryZoom(100, "out"), 75);
});

test("normalizeUiCoverageReport validates contract fields and rejects unsafe image paths", () => {
  const valid = uiCoverage.normalizeUiCoverageReport(sampleReport());
  assert.ok(valid !== null);
  assert.equal(valid.engine, "flashwright");
  assert.equal(valid.scope, "working-copy");

  assert.equal(uiCoverage.normalizeUiCoverageReport(sampleReport({ engine: "playwright" })), null);
  assert.equal(uiCoverage.normalizeUiCoverageReport(sampleReport({ version: 2 })), null);
  assert.equal(uiCoverage.normalizeUiCoverageReport(sampleReport({ scope: "git-head" })), null);
  assert.equal(uiCoverage.normalizeUiCoverageReport(sampleReport({ profile: "custom" })), null);
  assert.equal(
    uiCoverage.normalizeUiCoverageReport(
      sampleReport({
        routes: [
          {
            path: "/",
            source: "src/App.tsx",
            status: "captured",
            reason: "",
            states: [{ name: "bad", image: "../escape.png" }],
          },
        ],
      }),
    ),
    null,
  );
});

test("ReviewWorkspace exposes Screens / Explore UI entry only in desktop Tauri runtime", () => {
  withFakeWindow(false, () => {
    const webHtml = renderToStaticMarkup(
      React.createElement(reviewWorkspace.ReviewWorkspace, {
        active: true,
        repoPath: "/fixtures/demo-repo",
        onOpenInMap: () => {},
      }),
    );
    assert.ok(!webHtml.includes("Explore UI"), "web runtime must not expose desktop UI coverage entry");
  });

  withFakeWindow(true, () => {
    const desktopHtml = renderToStaticMarkup(
      React.createElement(reviewWorkspace.ReviewWorkspace, {
        active: true,
        repoPath: "/fixtures/demo-repo",
        onOpenInMap: () => {},
      }),
    );
    assert.ok(desktopHtml.includes("Explore UI"), "desktop runtime must show visible Explore UI entry");
    assert.ok(desktopHtml.includes("Screens"), "desktop runtime must show visible Screens entry");
  });
});

test("ReviewWorkspace hides UiCoverageToolbar when embeddedInAel is true", () => {
  withFakeWindow(true, () => {
    const embeddedHtml = renderToStaticMarkup(
      React.createElement(reviewWorkspace.ReviewWorkspace, {
        active: true,
        repoPath: "/fixtures/img-dental-dashboard",
        embeddedInAel: true,
        onOpenInMap: () => {},
      }),
    );
    assert.ok(!embeddedHtml.includes("Explore UI"));
    assert.ok(!embeddedHtml.includes("Screens"));
  });
});

test("UiCoverageView renders isolated mode, working copy only, profiles, repo identity, totals, statuses, and gaps", () => {
  const report = sampleReport({ workingCopyChanged: true, currentSourceFingerprint: "ffeeddccbbaa9988" });
  const html = renderToStaticMarkup(
    React.createElement(uiCoverage.UiCoverageView, {
      repoPath: "/fixtures/img-dental-dashboard",
      profile: "openmouth",
      report,
      running: false,
      loadingLatest: false,
      elapsedSeconds: 0,
      error: null,
      onProfileChange: () => {},
      onRun: () => {},
      onReloadLatest: () => {},
    }),
  );

  assert.ok(html.includes("Isolated synthetic mode"));
  assert.ok(html.includes("Working copy only"));
  assert.ok(html.includes("img-dental-dashboard@abcdef123456"));
  assert.ok(html.includes("1122334455667788"));
  assert.ok(html.includes("Local source changed"));
  assert.ok(html.includes("OpenMouth"));
  assert.ok(html.includes("Generic"));
  assert.ok(html.includes("Reopen last report"));
  assert.ok(html.includes("Coverage gaps"));
  assert.ok(html.includes("Route /billing failed with runtime error"));
  assert.ok(html.includes("/patients/:id"));
  assert.ok(html.includes("captured"));
  assert.ok(html.includes("redirected"));
  assert.ok(html.includes("failed"));
  assert.ok(html.includes("skipped"));
});

test("UiCoverageView shows busy progress state and disables run while running", () => {
  const html = renderToStaticMarkup(
    React.createElement(uiCoverage.UiCoverageView, {
      repoPath: "/fixtures/img-dental-dashboard",
      profile: "generic",
      report: null,
      running: true,
      loadingLatest: false,
      elapsedSeconds: 14,
      error: null,
      onProfileChange: () => {},
      onRun: () => {},
      onReloadLatest: () => {},
    }),
  );

  assert.ok(html.includes("Exploring UI"));
  assert.ok(html.includes("14s"));
  assert.ok(html.includes("disabled"));
});


function samplePropertiesReport(overrides: Record<string, unknown> = {}) {
  return {
    version: 1,
    engine: "bombadil" as const,
    profile: "openmouth" as const,
    scope: "working-copy" as const,
    status: "passed" as const,
    actions: 38,
    properties: [
      {
        name: "no_uncaught_errors",
        status: "passed" as const,
        detail: "Zero uncaught exceptions or console errors across 38 actions",
      },
      {
        name: "navigation_stays_rendered",
        status: "passed" as const,
        detail: "App shell stayed mounted on every synthetic clinic view",
      },
    ],
    trace: "/private/property-runs/run-1/trace.bombadil",
    notes: ["Bombadil explored synthetic OpenMouth clinic for 30s"],
    ...overrides,
  };
}

function renderView(overrides: Partial<Parameters<UiCoverageModule["UiCoverageView"]>[0]> = {}) {
  return renderToStaticMarkup(
    React.createElement(uiCoverage.UiCoverageView, {
      repoPath: "/fixtures/img-dental-dashboard",
      profile: "openmouth",
      report: sampleReport(),
      running: false,
      loadingLatest: false,
      elapsedSeconds: 0,
      error: null,
      propertiesReport: null,
      propertiesRunning: false,
      propertiesElapsedSeconds: 0,
      propertiesError: null,
      onProfileChange: () => {},
      onRun: () => {},
      onRunProperties: () => {},
      onReloadLatest: () => {},
      ...overrides,
    }),
  );
}

test("normalizeUiPropertiesReport validates Bombadil contract and rejects invalid payloads", () => {
  const valid = uiCoverage.normalizeUiPropertiesReport(samplePropertiesReport());
  assert.ok(valid !== null);
  assert.equal(valid.engine, "bombadil");
  assert.equal(valid.actions, 38);
  assert.equal(valid.trace, "/private/property-runs/run-1/trace.bombadil");
  assert.equal(valid.properties.length, 2);

  const explicitError = uiCoverage.normalizeUiPropertiesReport(
    samplePropertiesReport({
      status: "error",
      actions: 0,
      properties: [],
      trace: null,
      notes: ["Bombadil binary not found"],
    }),
  );
  assert.ok(explicitError !== null);
  assert.equal(explicitError.status, "error");
  assert.equal(explicitError.trace, null);

  const invalidCases: Array<[string, Record<string, unknown>]> = [
    ["wrong version", { version: 2 }],
    ["wrong engine", { engine: "flashwright" }],
    ["wrong profile", { profile: "custom" }],
    ["wrong scope", { scope: "git-head" }],
    ["invalid status", { status: "ok" }],
    ["negative actions", { actions: -1 }],
    ["fractional actions", { actions: 1.5 }],
    ["passed with zero actions", { actions: 0 }],
    ["passed without properties", { properties: [] }],
    ["passed without trace", { trace: null }],
    [
      "passed with violated property",
      { properties: [{ name: "broken", status: "violated", detail: "failed" }] },
    ],
    [
      "inconclusive with violated property",
      {
        status: "inconclusive",
        properties: [{ name: "broken", status: "violated", detail: "failed" }],
      },
    ],
    ["relative trace path", { trace: "trace.bombadil" }],
    ["traversal trace path", { trace: "/private/runs/../trace.bombadil" }],
    ["unexpected trace filename", { trace: "/private/runs/not-a-trace.json" }],
  ];
  for (const [label, overrides] of invalidCases) {
    assert.equal(
      uiCoverage.normalizeUiPropertiesReport(samplePropertiesReport(overrides)),
      null,
      `expected invalid properties payload to be rejected: ${label}`,
    );
  }
});

test("UiCoverageView renders Run property tests, trace, actions, and keeps captures separate", () => {
  const coverageReport = sampleReport();
  const propertiesReport = samplePropertiesReport({
    status: "violated",
    actions: 41,
    properties: [
      { name: "no_uncaught_errors", status: "passed", detail: "No pageerror observed" },
      {
        name: "appointment_modal_closes",
        status: "violated",
        detail: "Modal remained open after escape key on action #41",
      },
    ],
    trace: "/private/property-runs/run-2/trace.bombadil",
    notes: ["Counterexample recorded"],
  });
  const html = renderView({ report: coverageReport, propertiesReport });

  assert.ok(html.includes("Run property tests"));
  assert.ok(html.includes("Explore UI"));
  assert.ok(html.includes("Bombadil"));
  assert.ok(html.includes("41"));
  assert.ok(html.includes("/private/property-runs/run-2/trace.bombadil"));
  assert.ok(html.includes("appointment_modal_closes"));
  assert.ok(html.includes("Modal remained open after escape key on action #41"));
  assert.ok(html.includes("Counterexample recorded"));
  assert.ok(html.includes("randomized") || html.includes("invariants"));
  assert.equal(uiCoverage.summarizeUiCoverage(coverageReport).totalScreenshots, 3);
  assert.ok(html.includes("Screens"));
});

test("UiCoverageView shows property test busy and error states without clearing captures", () => {
  const busyHtml = renderView({
    profile: "generic",
    propertiesRunning: true,
    propertiesElapsedSeconds: 19,
  });
  assert.ok(busyHtml.includes("Running property tests"));
  assert.ok(busyHtml.includes("19s"));
  assert.ok(busyHtml.includes("disabled"));
  assert.ok(busyHtml.includes("Coverage gaps"));

  const errorHtml = renderView({
    profile: "generic",
    propertiesError: "Bombadil runner exited with status 1",
  });
  assert.ok(errorHtml.includes("Bombadil runner exited with status 1"));
  assert.ok(errorHtml.includes("/patients/:id"));
});

function nextRng(seed: number) {
  let state = (seed + 1) * 2654435761;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

const FUZZ_STATUSES = ["all", "captured", "redirected", "failed", "skipped"] as const;
const FUZZ_QUERIES = ["", "/", "billing", "patient", "filters", "missing", "nonexistent"];

function runFuzzOp(
  rand: () => number,
  zoom: number,
  baseReport: ReturnType<typeof sampleReport>,
  seed: number,
  op: number,
): number {
  const pick = rand();
  if (pick < 0.35) {
    const nextZoom = uiCoverage.stepGalleryZoom(zoom, rand() < 0.5 ? "in" : "out");
    assert.ok(nextZoom >= 50 && nextZoom <= 300, `seed=${seed} op=${op} zoom=${nextZoom}`);
    return nextZoom;
  }
  if (pick < 0.6) {
    const clamped = uiCoverage.clampGalleryZoom((rand() - 0.25) * 600);
    assert.ok(clamped >= 50 && clamped <= 300, `seed=${seed} op=${op} clamped=${clamped}`);
    return clamped;
  }
  if (pick < 0.85) {
    const status = FUZZ_STATUSES[Math.floor(rand() * FUZZ_STATUSES.length)];
    const query = FUZZ_QUERIES[Math.floor(rand() * FUZZ_QUERIES.length)];
    const filtered = uiCoverage.filterCoverageRoutes(baseReport.routes, status, query);
    assert.ok(filtered.length <= baseReport.routes.length);
    const mismatch = status === "all" ? null : filtered.find((route) => route.status !== status);
    assert.equal(mismatch ?? null, null, `seed=${seed} op=${op} wrong status`);
    return zoom;
  }
  if (pick < 0.93) {
    const actions = Math.floor(rand() * 5);
    const trace = rand() < 0.5 ? "/private/property-runs/run-f/trace.bombadil" : null;
    const status = rand() < 0.5 ? "passed" : "error";
    const normalized = uiCoverage.normalizeUiPropertiesReport(
      samplePropertiesReport({ actions, trace, status }),
    );
    if (status === "passed" && (actions === 0 || trace === null)) {
      assert.equal(normalized, null, `seed=${seed} op=${op} must reject untruthful passed`);
    }
    return zoom;
  }
  const summary = uiCoverage.summarizeUiCoverage(baseReport);
  assert.equal(
    summary.captured + summary.redirected + summary.failed + summary.skipped,
    summary.totalRoutes,
  );
  return zoom;
}

test("stateful fuzz: 50 seeds x 10k gallery filter, zoom, and report normalization ops", () => {
  const baseReport = sampleReport();
  for (let seed = 0; seed < 50; seed++) {
    const rand = nextRng(seed);
    let zoom = 100;
    for (let op = 0; op < 10_000; op++) {
      zoom = runFuzzOp(rand, zoom, baseReport, seed, op);
    }
    assert.ok(zoom >= 50 && zoom <= 300, `seed=${seed} final zoom=${zoom}`);
  }
});
