import { describe, it, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

import {
  collectRoutes,
  materializeRoutePath,
  normalizeRoutePath,
} from "./routes.mjs";

const tempDirs = [];

function createFixtureProject(files) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "routes-fixture-"));
  tempDirs.push(dir);

  for (const [relPath, content] of Object.entries(files)) {
    const absPath = path.join(dir, relPath);
    fs.mkdirSync(path.dirname(absPath), { recursive: true });
    fs.writeFileSync(absPath, content, "utf8");
  }
  return dir;
}

function createNestedRouterFixture() {
  const billingSource = [
    'import type { RouteObject } from "react-router-dom";',
    "export const billingRoutes = [",
    "  {",
    '    path: "billing",',
    "    element: <BillingLayout />,",
    "    children: [",
    "      { index: true, element: <BillingOverview /> },",
    '      { path: "invoices/:invoiceId", element: <InvoiceDetail /> },',
    '      { path: "legacy", loader: () => redirect("/billing") },',
    "    ],",
    "  },",
    "] satisfies RouteObject[];",
  ].join("\n");

  const routerSource = [
    'import { createBrowserRouter, Navigate, redirect } from "react-router-dom";',
    'import { billingRoutes } from "./routes/billing";',
    'const ROUTES = { SETTINGS: "settings" } as const;',
    "export const router = createBrowserRouter([",
    "  {",
    "    element: <AppLayout />,",
    "    children: [",
    '      { index: true, element: <Navigate to="/dashboard" replace /> },',
    '      { path: "dashboard", element: <Dashboard /> },',
    "      {",
    '        path: "patients",',
    "        element: <PatientsLayout />,",
    "        children: [",
    "          { index: true, element: <PatientsList /> },",
    '          { path: ":patientId", element: <PatientProfile /> },',
    '          { path: ":patientId/notes/:noteId?", element: <PatientNotes /> },',
    "        ],",
    "      },",
    "      {",
    "        path: ROUTES.SETTINGS,",
    '        children: [{ path: "team", Component: TeamSettings }],',
    "      },",
    "      ...billingRoutes,",
    "    ],",
    "  },",
    '  { path: "/login", element: <LoginPage /> },',
    '  { path: "*", element: <Navigate to="/dashboard" /> },',
    "]);",
  ].join("\n");

  return createFixtureProject({
    "src/routes/billing.tsx": billingSource,
    "src/router.tsx": routerSource,
  });
}

function createJsxRoutesFixture() {
  const appSource = [
    'import { Routes, Route, Navigate } from "react-router-dom";',
    "export function App() {",
    "  return (",
    "    <Routes>",
    '      <Route path="/" element={<Shell />}>',
    "        <Route index element={<Home />} />",
    '        <Route path="orders/:orderId" element={<OrderPage />} />',
    '        <Route path="old" element={<Navigate to="../orders/1" />} />',
    "      </Route>",
    "    </Routes>",
    "  );",
    "}",
  ].join("\n");

  return createFixtureProject({ "src/App.tsx": appSource });
}

function createBasenameFixture() {
  const routerSource = [
    'import { createBrowserRouter } from "react-router-dom";',
    "export const router = createBrowserRouter(",
    '  [{ path: "overview", element: <Overview /> }],',
    '  { basename: "/portal" },',
    ");",
  ].join("\n");

  return createFixtureProject({ "src/router.tsx": routerSource });
}

function createCircularImportFixture() {
  const sourceA = [
    'import { routesB } from "./b";',
    'import { outside } from "../../../etc/passwd";',
    'export const routesA = [{ path: "/alpha", element: Alpha }, ...routesB, ...outside];',
  ].join("\n");

  const sourceB = [
    'import { routesA } from "./a";',
    'export const routesB = [{ path: "/beta", element: Beta }, ...routesA];',
  ].join("\n");

  const mainSource = [
    'import { createBrowserRouter } from "react-router-dom";',
    'import { routesA } from "./a";',
    "export const router = createBrowserRouter(routesA);",
  ].join("\n");

  return createFixtureProject({
    "src/a.ts": sourceA,
    "src/b.ts": sourceB,
    "src/main.ts": mainSource,
  });
}

after(() => {
  for (const dir of tempDirs) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

describe("normalizeRoutePath", () => {
  it("normalizes slashes and relative segments cleanly", () => {
    assert.equal(normalizeRoutePath(""), "/");
    assert.equal(normalizeRoutePath("/"), "/");
    assert.equal(normalizeRoutePath("patients/"), "/patients");
    assert.equal(normalizeRoutePath("//patients///list/"), "/patients/list");
    assert.equal(normalizeRoutePath("/a/b/../c"), "/a/c");
  });
});

describe("materializeRoutePath", () => {
  it("substitutes dynamic and optional params from profile map", () => {
    const exact = materializeRoutePath("/orgs/:orgId/patients/:patientId", {
      orgId: "org-42",
      patientId: "pat-9",
    });
    assert.equal(exact.resolvedPath, "/orgs/org-42/patients/pat-9");
    assert.deepEqual(exact.missingParams, []);
    assert.equal(exact.usedFallback, false);

    const snakeToCamel = materializeRoutePath("/patients/:patient_id", {
      patientId: "pat-7",
    });
    assert.equal(snakeToCamel.resolvedPath, "/patients/pat-7");
    assert.deepEqual(snakeToCamel.missingParams, []);
    assert.equal(snakeToCamel.usedFallback, false);

    const missing = materializeRoutePath("/clinics/:clinicId/rooms/:roomId?", {});
    assert.equal(missing.resolvedPath, "/clinics/1/rooms/1");
    assert.deepEqual(missing.missingParams, ["clinicId", "roomId"]);
    assert.equal(missing.usedFallback, true);
  });
});

describe("collectRoutes AST collection", () => {
  it("collects nested router trees with index, redirects, params and wildcards", () => {
    const root = createNestedRouterFixture();
    const result = collectRoutes(root);
    const byPath = new Map(result.routes.map((route) => [route.path, route]));

    assert.equal(byPath.has("/"), true);
    assert.equal(byPath.get("/").isIndex, true);
    assert.equal(byPath.get("/").isRedirect, true);
    assert.equal(byPath.get("/").redirectTo, "/dashboard");

    assert.equal(byPath.has("/dashboard"), true);
    assert.equal(byPath.get("/dashboard").isRedirect, false);
    assert.match(byPath.get("/dashboard").source, /^src\/router\.tsx:\d+$/);

    assert.equal(byPath.has("/patients"), true);
    assert.equal(byPath.get("/patients").isIndex, true);
    assert.deepEqual(byPath.get("/patients/:patientId").params, ["patientId"]);
    assert.deepEqual(
      byPath.get("/patients/:patientId/notes/:noteId?").params,
      ["patientId", "noteId"],
    );

    assert.equal(byPath.has("/settings/team"), true);
    assert.equal(byPath.has("/settings"), false);

    assert.equal(byPath.has("/billing"), true);
    assert.match(byPath.get("/billing").source, /^src\/routes\/billing\.tsx:\d+$/);
    assert.deepEqual(byPath.get("/billing/invoices/:invoiceId").params, ["invoiceId"]);
    assert.equal(byPath.get("/billing/legacy").isRedirect, true);
    assert.equal(byPath.get("/billing/legacy").redirectTo, "/billing");

    assert.equal(byPath.has("/login"), true);
    assert.equal(byPath.get("/*").isWildcard, true);
    assert.equal(byPath.get("/*").isRedirect, true);
    assert.equal(byPath.get("/*").redirectTo, "/dashboard");
  });

  it("collects JSX Routes definitions and router basename", () => {
    const jsxRoot = createJsxRoutesFixture();
    const jsxResult = collectRoutes(jsxRoot);
    const paths = jsxResult.routes.map((route) => route.path);

    assert.deepEqual(paths, ["/", "/orders/:orderId", "/old"]);
    const oldRoute = jsxResult.routes.find((route) => route.path === "/old");
    assert.equal(oldRoute.isRedirect, true);
    assert.equal(oldRoute.redirectTo, "/orders/1");

    const baseRoot = createBasenameFixture();
    const baseResult = collectRoutes(baseRoot);
    assert.deepEqual(
      baseResult.routes.map((route) => route.path),
      ["/portal/overview"],
    );
  });

  it("handles circular imports and rejects path traversal imports safely", () => {
    const root = createCircularImportFixture();
    const { routes, warnings } = collectRoutes(root);
    const discoveredSet = new Set(routes.map((item) => item.path));

    assert.equal(discoveredSet.has("/alpha"), true);
    assert.equal(discoveredSet.has("/beta"), true);
    assert.equal(warnings.length > 0, true);
  });

  it("returns deterministic order and empty routes for apps without router AST", () => {
    const root = createFixtureProject({
      "src/index.tsx": 'export const title = "Plain App";',
    });

    const first = collectRoutes(root);
    const second = collectRoutes(root);
    assert.deepEqual(first, second);
    assert.deepEqual(first.routes, []);
  });
});
