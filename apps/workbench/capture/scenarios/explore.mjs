import crypto from "node:crypto";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

function loadFlashwright() {
  const roots = [
    import.meta.url,
    process.env.ULTRON_UI_TOOLS_NODE_MODULES
      ? path.join(process.env.ULTRON_UI_TOOLS_NODE_MODULES, "_")
      : null,
    process.env.ULTRON_UI_TOOLS_DIR
      ? path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules", "_")
      : null,
  ].filter(Boolean);
  for (const base of roots) {
    try {
      return createRequire(base)("flashwright");
    } catch (err) {
      if (err?.code !== "MODULE_NOT_FOUND") {
        throw err;
      }
    }
  }
  throw new Error(
    "Unable to resolve flashwright; set ULTRON_UI_TOOLS_DIR or ULTRON_UI_TOOLS_NODE_MODULES",
  );
}

const { chromium } = loadFlashwright();

import {
  collectRoutes,
  materializeRoutePath,
  normalizeRoutePath,
} from "./routes.mjs";

const DEFAULT_EXECUTABLE_PATH = "/usr/bin/chromium";

const VIEWPORTS = {
  desktop: { width: 1440, height: 900 },
  mobile: { width: 390, height: 844 },
};

const DEFAULT_BUDGET = {
  maxTimeMs: 90_000,
  maxRoutes: 40,
  maxScreenshots: 80,
  maxControlsPerRoute: 6,
  routeTimeoutMs: 10_000,
  settleTimeoutMs: 2_500,
  seed: 1337,
};

const LOGIN_PATH_RE = /^\/(login|signin|sign-in|log-in|auth(\/login|\/signin)?)$/i;

const DESTRUCTIVE_TERMS = [
  "delete", "remove", "destroy", "drop", "purge", "reset", "clear", "erase",
  "revoke", "cancel", "archive", "logout", "log out", "sign out", "signout",
  "submit", "save", "confirm", "publish", "send", "pay", "charge", "purchase",
  "checkout", "export", "download", "print", "import", "upload", "invite",
  "disconnect", "deactivate", "disable", "suspend", "ban", "block", "terminate",
  "approve", "reject",
];

const DESTRUCTIVE_LABEL_RE = new RegExp(`\\b(${DESTRUCTIVE_TERMS.join("|")})\\b`, "i");

const LOADING_ONLY_RE =
  /^(loading|please wait|fetching|initializing|connecting|preparing|checking session)[.\u2026!\s]*$/i;

const BROKEN_SCREEN_PHRASES = [
  "unexpected application error",
  "something went wrong",
  "cannot read propert",
  "uncaught referenceerror",
  "uncaught typeerror",
  "page not found",
  "404 not found",
  "failed to fetch dynamically imported module",
  "internal server error",
];

const BROKEN_SCREEN_RE = new RegExp(`\\b(${BROKEN_SCREEN_PHRASES.join("|")})\\b`, "i");

const UNAVAILABLE_HEADING_RE =
  /\b(link unavailable|temporarily unavailable|service unavailable|feature unavailable|page unavailable|content unavailable|not available|unable to load|failed to load|error loading|access denied|forbidden|unauthorized|not implemented)\b/i;

const UNAVAILABLE_BODY_RE =
  /\b(invalid,\s*expired|invalid or expired|link is invalid|expired or already used|could not be loaded|failed to load|unable to load|temporarily unavailable|service unavailable|not implemented)\b/i;

const STATIC_ASSET_EXT_RE =
  /\.(js|mjs|cjs|ts|tsx|jsx|css|scss|less|png|jpe?g|gif|svg|webp|ico|woff2?|ttf|eot|map|html|wasm)$/i;

const VITE_INTERNAL_PREFIXES = [
  "/@vite",
  "/@react-refresh",
  "/@fs/",
  "/@id/",
  "/node_modules/",
  "/src/",
];

const API_PATH_RE = /^\/(api|v\d+|trpc|graphql|rpc|rest|auth)(\/|$)/i;

const LOGIN_HEADING_RE = /\b(sign in|log in|login|authenticate)\b/i;

const JWT_SEGMENT = "[A-Za-z0-9_-]{10,}";
const SECRET_PATTERNS = [
  /\bBearer\s+[A-Za-z0-9._~+/=-]{6,}/gi,
  /\bsk-[A-Za-z0-9_-]{6,}/gi,
  /\b(token|api[_-]?key|secret|password|cookie)\s*[:=]\s*[^\s,;'"&]+/gi,
  new RegExp(`\\beyJ${JWT_SEGMENT}\\.${JWT_SEGMENT}\\.${JWT_SEGMENT}`, "g"),
];

const MAX_GAPS = 100;
const MAX_TEXT_LEN = 180;

export function sanitizeMessage(raw) {
  let text = String(raw ?? "").replace(/\s+/g, " ").trim();
  for (const pattern of SECRET_PATTERNS) {
    text = text.replace(pattern, "[REDACTED]");
  }
  if (text.length > MAX_TEXT_LEN) {
    return `${text.slice(0, MAX_TEXT_LEN - 3)}...`;
  }
  return text;
}

function isTimeoutError(err) {
  return err?.name === "TimeoutError" || /timeout/i.test(String(err?.message ?? ""));
}

function createSeededRng(seed) {
  let state = Number(seed) >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
}

function slugify(value, fallback = "item") {
  const cleaned = String(value ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
  return cleaned || fallback;
}

export function createGenericProfile() {
  const params = {
    id: "1",
    patientId: "1",
    userId: "1",
    itemId: "1",
    orgId: "1",
    slug: "sample",
    tab: "overview",
  };

  function respond(method, target) {
    const lower = String(target ?? "").split("?")[0].toLowerCase();
    if (/\/(me|session|auth|profile|user|account)(\/|$)/.test(lower)) {
      return {
        status: 200,
        json: {
          authenticated: true,
          user: {
            id: "user-1",
            email: "demo@example.test",
            name: "Demo User",
            role: "admin",
          },
          session: { active: true },
        },
      };
    }

    const segments = lower.split("/").filter(Boolean);
    const tail = segments.at(-1) ?? "";
    if (segments.length >= 2 && (/^\d+$/.test(tail) || /^[a-z]+-\d+$/.test(tail))) {
      return {
        status: 200,
        json: {
          ok: true,
          id: tail,
          name: `Sample ${tail}`,
          title: `Sample ${tail}`,
          status: "active",
          data: { id: tail, name: `Sample ${tail}` },
        },
      };
    }

    if (method !== "GET" && method !== "HEAD") {
      return { status: 200, json: { ok: true, id: "1" } };
    }

    const sampleItem = { id: "1", name: "Sample Item", title: "Sample Item", status: "active" };
    return {
      status: 200,
      json: {
        ok: true,
        items: [sampleItem],
        data: [sampleItem],
        results: [sampleItem],
        total: 1,
      },
    };
  }

  return { respond, params };
}

async function loadMockProfile(profile) {
  if (profile === "generic") {
    return createGenericProfile();
  }

  if (profile === "openmouth") {
    const modUrl = new URL("./openmouth.mjs", import.meta.url);
    const openmouthMod = await import(modUrl.href);
    if (!(openmouthMod.createOpenmouth instanceof Function)) {
      throw new Error("openmouth.mjs must export createOpenmouth()");
    }
    const handler = openmouthMod.createOpenmouth();
    if (!handler || !(handler.respond instanceof Function) || !handler.params) {
      throw new Error("createOpenmouth() must return { respond, params }");
    }
    return handler;
  }

  throw new Error(`Unsupported coverage profile: ${String(profile)}`);
}

function computeSourceFingerprint(rootDir) {
  const hash = crypto.createHash("sha256");
  const srcDir = path.join(rootDir, "src");
  const hasSrcDir = fs.existsSync(srcDir) && fs.statSync(srcDir).isDirectory();
  const startDir = hasSrcDir ? srcDir : rootDir;
  const files = [];
  const stack = [startDir];

  while (stack.length > 0 && files.length < 500) {
    const current = stack.pop();
    const entries = fs.readdirSync(current, { withFileTypes: true });
    for (const entry of entries) {
      if (entry.name.startsWith(".") || entry.name === "node_modules" || entry.name === "dist") {
        continue;
      }
      const fullPath = path.join(current, entry.name);
      if (entry.isDirectory()) {
        stack.push(fullPath);
      } else if (entry.isFile()) {
        files.push(fullPath);
      }
    }
  }

  files.sort();
  for (const filePath of files) {
    const rel = path.relative(rootDir, filePath).split(path.sep).join("/");
    hash.update(rel);
    hash.update("\0");
    hash.update(fs.readFileSync(filePath));
    hash.update("\0");
  }
  return `sha256:${hash.digest("hex").slice(0, 16)}`;
}

function isViteInternalPath(pathname) {
  return VITE_INTERNAL_PREFIXES.some((prefix) => pathname.startsWith(prefix));
}

function parseRequestBody(request) {
  const raw = request.postData();
  if (!raw) {
    return null;
  }
  try {
    return JSON.parse(raw);
  } catch {
    return raw;
  }
}

function callMockProfile(profileHandler, method, target, body, tracker) {
  const pathname = target.split("?")[0];
  let reply;
  try {
    reply = profileHandler.respond(method, target, body);
  } catch (err) {
    const detail = sanitizeMessage(err?.message ?? String(err));
    tracker.apiErrors.push(`mock handler error on ${method} ${pathname}: ${detail}`);
    reply = { status: 500, json: { error: "mock handler failed" } };
  }

  const status = typeof reply?.status === "number" ? reply.status : 200;
  const payload = reply && Object.hasOwn(reply, "json") ? reply.json : {};
  if (Array.isArray(tracker.routeApiCalls)) {
    tracker.routeApiCalls.push({ method, pathname, status });
  }
  if (status >= 500) {
    tracker.apiErrors.push(`mock API ${status} on ${method} ${pathname}`);
  }
  return { status, payload };
}

async function fulfillMockApi(route, target, profileHandler, tracker) {
  const method = route.request().method().toUpperCase();

  if (method === "OPTIONS") {
    await route.fulfill({
      status: 204,
      headers: {
        "access-control-allow-origin": "*",
        "access-control-allow-methods": "GET,POST,PUT,PATCH,DELETE,OPTIONS",
        "access-control-allow-headers": "*",
      },
      body: "",
    });
    return;
  }

  const reply = callMockProfile(
    profileHandler,
    method,
    target,
    parseRequestBody(route.request()),
    tracker,
  );

  await route.fulfill({
    status: reply.status,
    contentType: "application/json; charset=utf-8",
    headers: {
      "access-control-allow-origin": "*",
      "cache-control": "no-store",
    },
    body: JSON.stringify(reply.payload ?? {}),
  });
}

async function installNetworkInterception(context, baseOrigin, profileHandler, tracker) {
  await context.route("**/*", async (route) => {
    const request = route.request();
    let reqUrl;
    try {
      reqUrl = new URL(request.url());
    } catch {
      await route.abort("blockedbyclient");
      return;
    }

    if (reqUrl.protocol === "data:" || reqUrl.protocol === "blob:") {
      await route.continue();
      return;
    }

    const target = `${reqUrl.pathname}${reqUrl.search}`;
    const resourceType = request.resourceType();
    const isApiLike =
      API_PATH_RE.test(reqUrl.pathname) ||
      resourceType === "fetch" ||
      resourceType === "xhr";

    if (reqUrl.origin !== baseOrigin) {
      if (isApiLike) {
        await fulfillMockApi(route, target, profileHandler, tracker);
        return;
      }
      await route.abort("blockedbyclient");
      return;
    }

    if (API_PATH_RE.test(reqUrl.pathname)) {
      await fulfillMockApi(route, target, profileHandler, tracker);
      return;
    }

    const isSameOriginAsset =
      isViteInternalPath(reqUrl.pathname) || STATIC_ASSET_EXT_RE.test(reqUrl.pathname);

    if ((resourceType === "fetch" || resourceType === "xhr") && !isSameOriginAsset) {
      await fulfillMockApi(route, target, profileHandler, tracker);
      return;
    }

    await route.continue();
  });
}

async function waitTwoFrames(page) {
  await page.evaluate(
    () =>
      new Promise((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(resolve);
        });
      }),
  );
}

async function waitForScreenSettle(page, settleTimeoutMs) {
  try {
    await page.waitForFunction(
      () => {
        if (document.readyState === "loading") {
          return false;
        }
        const text = (document.body?.innerText ?? "").trim();
        const loadingNodes = document.querySelectorAll(
          '[role="progressbar"], [aria-busy="true"], .spinner, .skeleton',
        );
        const loadingVisible = Array.from(loadingNodes).some((node) => {
          const rect = node.getBoundingClientRect();
          return rect.width > 0 && rect.height > 0;
        });
        if (loadingVisible && (!text || /^(loading|please wait|fetching)/i.test(text))) {
          return false;
        }
        return text.length > 0 || document.querySelector("canvas, svg, img") !== null;
      },
      null,
      { timeout: settleTimeoutMs },
    );
  } catch (err) {
    if (!isTimeoutError(err)) {
      throw err;
    }
  }
  await waitTwoFrames(page);
}

async function inspectScreenSnapshot(page) {
  return page.evaluate(() => {
    const text = (document.body?.innerText ?? "").trim();

    const loadingNodes = document.querySelectorAll(
      '[role="progressbar"], [aria-busy="true"], .spinner, .skeleton',
    );
    const hasLoadingIndicator = Array.from(loadingNodes).some((node) => {
      const rect = node.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    });

    const hasViteOverlay = document.querySelector("vite-error-overlay") !== null;

    const hasMedia = Array.from(document.querySelectorAll("canvas, svg, img")).some((node) => {
      const rect = node.getBoundingClientRect();
      return rect.width >= 16 && rect.height >= 16;
    });

    const passwordInputs = document.querySelectorAll('input[type="password"]');
    const hasPasswordInput = Array.from(passwordInputs).some((node) => {
      const rect = node.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    });

    const headingNodes = document.querySelectorAll("h1, h2, h3, button, [role='heading']");
    const headingAndButtons = Array.from(headingNodes)
      .map((node) => (node.textContent ?? "").trim())
      .join(" ");

    const titleNodes = document.querySelectorAll(
      'h1, h2, h3, [role="heading"], [data-slot="card-title"]',
    );
    const titleAndHeadings = Array.from(titleNodes)
      .map((node) => (node.textContent ?? "").trim())
      .filter(Boolean)
      .join(" ");

    const formControlNodes = document.querySelectorAll(
      'input, textarea, select, canvas, table, [role="grid"], [role="table"], [role="textbox"]',
    );
    const hasFormControls = Array.from(formControlNodes).some((node) => {
      const rect = node.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    });

    return {
      text,
      hasLoadingIndicator,
      hasViteOverlay,
      hasMedia,
      hasPasswordInput,
      headingAndButtons,
      titleAndHeadings,
      hasFormControls,
      pathname: window.location.pathname,
    };
  });
}

function summarizeApiFailures(apiCalls) {
  const seen = new Set();
  const list = [];
  for (const call of apiCalls ?? []) {
    if (call.status < 500) {
      continue;
    }
    const label = `${call.method} ${call.pathname} (${call.status})`;
    if (!seen.has(label)) {
      seen.add(label);
      list.push(label);
    }
  }
  return list;
}

function detectUnavailableScreen(snapshot, expectedPath, apiFailures) {
  const hasUnavailableHeading =
    !snapshot.hasFormControls && UNAVAILABLE_HEADING_RE.test(snapshot.titleAndHeadings ?? "");
  const hasUnavailableBody =
    !snapshot.hasFormControls &&
    snapshot.text.length < 300 &&
    UNAVAILABLE_BODY_RE.test(snapshot.text);
  if (!hasUnavailableHeading && !hasUnavailableBody) {
    return null;
  }
  const detail = sanitizeMessage(snapshot.titleAndHeadings || snapshot.text);
  const apiNote = apiFailures.length > 0 ? ` (mock API: ${apiFailures.join(", ")})` : "";
  return {
    status: "failed",
    reason: `unavailable screen: ${detail}${apiNote}`,
    gap: `route ${expectedPath} rendered unavailable/error screen: ${detail}${apiNote}`,
    preserveErrorCapture: true,
  };
}

function classifyScreen(snapshot, expectedPath, runtimeState, seenLoginScreen) {
  const actualPath = normalizeRoutePath(snapshot.pathname);

  if (runtimeState.httpStatus >= 400) {
    return {
      status: "failed",
      reason: `http ${runtimeState.httpStatus}`,
      gap: `route ${expectedPath} returned HTTP ${runtimeState.httpStatus}`,
    };
  }

  if (snapshot.hasViteOverlay) {
    return {
      status: "failed",
      reason: "broken screen: vite error overlay",
      gap: `route ${expectedPath} rendered Vite error overlay`,
    };
  }

  if (runtimeState.pageErrors.length > 0) {
    const detail = sanitizeMessage(runtimeState.pageErrors[0]);
    return {
      status: "failed",
      reason: `broken screen: ${detail}`,
      gap: `route ${expectedPath} threw uncaught error: ${detail}`,
    };
  }

  if (BROKEN_SCREEN_RE.test(snapshot.text)) {
    return {
      status: "failed",
      reason: "broken screen: error boundary rendered",
      gap: `route ${expectedPath} rendered an error boundary`,
    };
  }

  if (actualPath !== expectedPath) {
    const isLoginTarget = LOGIN_PATH_RE.test(actualPath);
    const gap = isLoginTarget
      ? `route ${expectedPath} redirected to login (${actualPath})`
      : `route ${expectedPath} redirected to ${actualPath}`;
    return {
      status: "redirected",
      reason: `redirected to ${actualPath}`,
      redirectTarget: actualPath,
      gap,
    };
  }

  if (snapshot.text.length === 0 && !snapshot.hasMedia) {
    return {
      status: "failed",
      reason: "blank screen",
      gap: `route ${expectedPath} rendered a blank screen`,
    };
  }

  const stuckLoading =
    LOADING_ONLY_RE.test(snapshot.text) ||
    (snapshot.hasLoadingIndicator && snapshot.text.length < 40);
  if (stuckLoading) {
    return {
      status: "failed",
      reason: "stuck on loading state",
      gap: `route ${expectedPath} stayed stuck on a loading state`,
    };
  }

  const isLoginPath = LOGIN_PATH_RE.test(expectedPath);
  const hasLoginHeading = LOGIN_HEADING_RE.test(snapshot.headingAndButtons);
  const looksLikeLoginForm = snapshot.hasPasswordInput && hasLoginHeading;

  if (looksLikeLoginForm && !isLoginPath) {
    return {
      status: "failed",
      reason: "auth wall login screen rendered",
      gap: `route ${expectedPath} rendered a login screen instead of route content`,
    };
  }

  if (isLoginPath && (looksLikeLoginForm || hasLoginHeading)) {
    if (seenLoginScreen) {
      return {
        status: "skipped",
        reason: "duplicate login screen",
        gap: `route ${expectedPath} skipped as duplicate login screen`,
      };
    }
    return { status: "captured", reason: "", isLoginScreen: true };
  }

  const unavailable = detectUnavailableScreen(
    snapshot,
    expectedPath,
    summarizeApiFailures(runtimeState.apiCalls),
  );
  if (unavailable) {
    return unavailable;
  }

  return { status: "captured", reason: "", isLoginScreen: false };
}

async function saveScreenshot(page, outDir, routeIndex, routePath, stateName, budget, usedNames) {
  if (budget.screenshots >= budget.maxScreenshots) {
    budget.hitScreenshotCap = true;
    return null;
  }

  const routeSlug = slugify(routePath === "/" ? "home" : routePath, "route");
  const stateSlug = slugify(stateName, "state");
  const prefix = `r${String(routeIndex).padStart(2, "0")}-${routeSlug}-${stateSlug}`;
  let baseName = `${prefix}.png`;
  let suffix = 2;

  while (usedNames.has(baseName)) {
    baseName = `${prefix}-${suffix}.png`;
    suffix += 1;
  }
  usedNames.add(baseName);

  const bytes = await page.screenshot({ type: "png", animations: "disabled" });
  fs.writeFileSync(path.join(outDir, baseName), bytes);
  budget.screenshots += 1;
  return { name: stateName, image: baseName };
}

async function discoverSameOriginLinks(page, baseOrigin) {
  return page.evaluate((origin) => {
    const links = [];
    for (const anchor of document.querySelectorAll("a[href]")) {
      const rawHref = anchor.getAttribute("href");
      if (!rawHref || rawHref.startsWith("#") || /^(mailto|tel|javascript):/i.test(rawHref)) {
        continue;
      }
      try {
        const parsed = new URL(rawHref, origin);
        if (parsed.origin === origin) {
          links.push(parsed.pathname);
        }
      } catch {
        continue;
      }
    }
    return [...new Set(links)];
  }, baseOrigin);
}

async function collectInteractiveControls(page) {
  return page.evaluate(() => {
    const safeCandidates = [];
    const skippedControls = [];
    const seen = new Set();
    let seq = 0;

    function getLabel(el) {
      const raw =
        el.getAttribute("aria-label") ||
        el.innerText ||
        el.textContent ||
        el.getAttribute("title") ||
        "";
      return raw.replace(/\s+/g, " ").trim();
    }

    function isVisible(el) {
      if (el.disabled || el.getAttribute("aria-disabled") === "true") {
        return false;
      }
      const rect = el.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    }

    const selector = 'button, input[type="submit"], [role="tab"]';
    for (const el of document.querySelectorAll(selector)) {
      if (seen.has(el) || !isVisible(el)) {
        continue;
      }
      seen.add(el);

      const label = getLabel(el);
      const tag = el.tagName.toLowerCase();
      const typeAttr = (el.getAttribute("type") || "").toLowerCase();
      const insideForm = el.closest("form") !== null;
      const isSubmit =
        typeAttr === "submit" ||
        (tag === "button" && insideForm && typeAttr !== "button" && !el.getAttribute("role"));

      if (isSubmit) {
        skippedControls.push({ label: label || "submit", reason: "submit" });
        continue;
      }

      const role = el.getAttribute("role");
      const hasPopup = el.getAttribute("aria-haspopup");
      const ariaExpanded = el.getAttribute("aria-expanded");
      const dataState = el.getAttribute("data-state");

      let kind = null;
      if (role === "tab" && el.getAttribute("aria-selected") !== "true") {
        kind = "tab";
      } else if (hasPopup === "dialog") {
        kind = "dialog";
      } else if (
        hasPopup === "menu" ||
        hasPopup === "listbox" ||
        ariaExpanded === "false" ||
        dataState === "closed"
      ) {
        kind = "menu";
      }

      if (!kind) {
        skippedControls.push({ label, reason: "plain-button" });
        continue;
      }

      seq += 1;
      const token = `cov-${seq}`;
      el.setAttribute("data-ultron-cov-id", token);
      safeCandidates.push({ token, kind, label: label || kind });
    }

    return { safeCandidates, skippedControls };
  });
}

async function captureControlStateSignature(page) {
  return page.evaluate(() => {
    const activeTabs = Array.from(document.querySelectorAll('[role="tab"][aria-selected="true"]'))
      .map((el) => (el.textContent ?? "").trim())
      .join("|");
    const openDialogs = document.querySelectorAll('[role="dialog"], [aria-modal="true"]').length;
    const openMenus = document.querySelectorAll('[role="menu"], [role="listbox"]').length;
    const textSample = (document.body?.innerText ?? "").trim().slice(0, 400);

    return {
      pathname: window.location.pathname,
      activeTabs,
      openDialogs,
      openMenus,
      textSample,
    };
  });
}

function selectBoundedControls(candidates, maxControls, rng) {
  const priority = { tab: 0, dialog: 1, menu: 2 };
  const sorted = [...candidates].sort((left, right) => {
    const diff = (priority[left.kind] ?? 9) - (priority[right.kind] ?? 9);
    return diff !== 0 ? diff : left.label.localeCompare(right.label);
  });

  if (sorted.length <= maxControls) {
    return sorted;
  }

  for (let idx = sorted.length - 1; idx > 0; idx -= 1) {
    const swapIdx = Math.floor(rng() * (idx + 1));
    const temp = sorted[idx];
    sorted[idx] = sorted[swapIdx];
    sorted[swapIdx] = temp;
  }
  return sorted.slice(0, maxControls);
}

function recordSkippedControlGap(gaps, routePath, rawLabel) {
  const label = sanitizeMessage(rawLabel);
  gaps.add(`skipped destructive/submit control on ${routePath}: ${label}`);
}

async function returnToRoute(page, routeInfo, budget, gaps) {
  const url = new URL(routeInfo.resolvedPath, routeInfo.baseUrl).toString();
  try {
    await page.goto(url, { waitUntil: "networkidle", timeout: budget.routeTimeoutMs });
  } catch (err) {
    gaps.add(`return navigation failed on ${routeInfo.resolvedPath}: ${sanitizeMessage(err?.message)}`);
    return;
  }
  await waitForScreenSettle(page, budget.settleTimeoutMs);
}

async function dismissOpenOverlay(page, routePath, gaps) {
  try {
    await page.keyboard.press("Escape");
  } catch (err) {
    gaps.add(`overlay dismiss failed on ${routePath}: ${sanitizeMessage(err?.message)}`);
    return;
  }
  await waitTwoFrames(page);
}

async function exploreRouteControls(
  page,
  routeInfo,
  outDir,
  budget,
  usedNames,
  runtimeState,
  discoveredLinks,
  gaps,
  rng,
) {
  const { safeCandidates, skippedControls } = await collectInteractiveControls(page);

  for (const skipped of skippedControls) {
    if (skipped.reason === "submit" || DESTRUCTIVE_LABEL_RE.test(skipped.label)) {
      recordSkippedControlGap(gaps, routeInfo.resolvedPath, skipped.label);
    }
  }

  const allowed = [];
  for (const candidate of safeCandidates) {
    if (DESTRUCTIVE_LABEL_RE.test(candidate.label)) {
      recordSkippedControlGap(gaps, routeInfo.resolvedPath, candidate.label);
      continue;
    }
    allowed.push(candidate);
  }

  const chosen = selectBoundedControls(allowed, budget.maxControlsPerRoute, rng);
  const controlStates = [];

  for (const control of chosen) {
    if (Date.now() >= budget.deadlineMs || budget.screenshots >= budget.maxScreenshots) {
      break;
    }

    const before = await captureControlStateSignature(page);
    const errorsBefore = runtimeState.pageErrors.length;
    const locator = page.locator(`[data-ultron-cov-id="${control.token}"]`).first();

    try {
      await locator.click({ timeout: 2_000 });
    } catch {
      gaps.add(`control interaction failed on ${routeInfo.resolvedPath}: ${control.label}`);
      continue;
    }

    await waitTwoFrames(page);
    const after = await captureControlStateSignature(page);

    if (runtimeState.pageErrors.length > errorsBefore) {
      const detail = sanitizeMessage(runtimeState.pageErrors.at(-1));
      gaps.add(`control "${control.label}" on ${routeInfo.resolvedPath} threw error: ${detail}`);
      continue;
    }

    if (normalizeRoutePath(after.pathname) !== normalizeRoutePath(before.pathname)) {
      discoveredLinks.add(normalizeRoutePath(after.pathname));
      await returnToRoute(page, routeInfo, budget, gaps);
      continue;
    }

    const stateChanged =
      after.openDialogs !== before.openDialogs ||
      after.openMenus !== before.openMenus ||
      after.activeTabs !== before.activeTabs ||
      after.textSample !== before.textSample;

    if (!stateChanged) {
      continue;
    }

    const stateName = `${control.kind}:${slugify(control.label, control.kind)}`;
    const shot = await saveScreenshot(
      page,
      outDir,
      routeInfo.index,
      routeInfo.resolvedPath,
      stateName,
      budget,
      usedNames,
    );
    if (shot) {
      controlStates.push(shot);
    }

    if (after.openDialogs > 0 || after.openMenus > 0) {
      await dismissOpenOverlay(page, routeInfo.resolvedPath, gaps);
    }
  }

  return controlStates;
}

function buildInitialRouteQueue(collectedRoutes, profileParams, gaps) {
  const queue = [];
  const seenResolved = new Set();

  for (const route of collectedRoutes) {
    if (route.isWildcard) {
      queue.push({
        pattern: route.path,
        resolvedPath: route.path,
        source: route.source,
        isWildcard: true,
        isRedirect: route.isRedirect,
        redirectTo: route.redirectTo,
      });
      continue;
    }

    const materialized = materializeRoutePath(route.path, profileParams);
    if (materialized.usedFallback) {
      const missingList = materialized.missingParams.join(", ");
      gaps.add(`route ${route.path} used synthetic fallback for params: ${missingList}`);
    }

    if (seenResolved.has(materialized.resolvedPath)) {
      continue;
    }
    seenResolved.add(materialized.resolvedPath);
    queue.push({
      pattern: route.path,
      resolvedPath: materialized.resolvedPath,
      source: route.source,
      isWildcard: false,
      isRedirect: route.isRedirect,
      redirectTo: route.redirectTo,
    });
  }

  if (queue.length === 0) {
    seenResolved.add("/");
    queue.push({
      pattern: "/",
      resolvedPath: "/",
      source: "discovered:default-root",
      isWildcard: false,
      isRedirect: false,
      redirectTo: null,
    });
  }

  return { queue, seenResolved };
}

function classifyWildcardRoute(item) {
  if (item.isRedirect && item.redirectTo) {
    return {
      path: item.pattern,
      source: item.source,
      status: "redirected",
      reason: `static redirect to ${item.redirectTo}`,
      states: [],
    };
  }
  return {
    path: item.pattern,
    source: item.source,
    status: "skipped",
    reason: "wildcard catch-all route",
    states: [],
  };
}

function checkBudgetSkip(item, budget) {
  if (Date.now() >= budget.deadlineMs) {
    budget.hitTimeCap = true;
    return "budget cap reached (maxTimeMs)";
  }
  if (budget.routesAttempted >= budget.maxRoutes) {
    budget.hitRouteCap = true;
    return "budget cap reached (maxRoutes)";
  }
  if (budget.screenshots >= budget.maxScreenshots) {
    budget.hitScreenshotCap = true;
    return "budget cap reached (maxScreenshots)";
  }
  return null;
}

function enqueueDiscoveredRoute(rawPath, source, seenResolved, queue) {
  const normalized = normalizeRoutePath(rawPath);
  if (
    seenResolved.has(normalized) ||
    STATIC_ASSET_EXT_RE.test(normalized) ||
    API_PATH_RE.test(normalized)
  ) {
    return;
  }
  seenResolved.add(normalized);
  queue.push({
    pattern: normalized,
    resolvedPath: normalized,
    source,
    isWildcard: false,
    isRedirect: false,
    redirectTo: null,
  });
}

async function captureMobileState(page, routeIndex, routePath, outDir, budget, usedNames, gaps) {
  if (Date.now() >= budget.deadlineMs || budget.screenshots >= budget.maxScreenshots) {
    gaps.add(`mobile viewport skipped on ${routePath} due to budget cap`);
    return null;
  }

  await page.setViewportSize(VIEWPORTS.mobile);
  await waitTwoFrames(page);

  const mobileSnap = await inspectScreenSnapshot(page);
  if (mobileSnap.text.length === 0 && !mobileSnap.hasMedia) {
    gaps.add(`mobile viewport rendered blank on ${routePath}`);
    return null;
  }

  return saveScreenshot(page, outDir, routeIndex, routePath, "mobile", budget, usedNames);
}

function scenarioApplies(scenario, routeInfo, env) {
  if (!scenario || !(scenario.run instanceof Function) || !(scenario.match instanceof Function)) {
    return false;
  }
  const name = String(scenario.name || "scenario");
  if (scenario.once && env.ranScenarios.has(name)) {
    return false;
  }
  return Boolean(scenario.match(routeInfo.resolvedPath, routeInfo.pattern));
}

async function runProfileScenarios(page, routeInfo, env) {
  const scenarios = env.profileHandler?.scenarios;
  if (!Array.isArray(scenarios) || scenarios.length === 0) {
    return [];
  }

  const shots = [];
  for (const scenario of scenarios) {
    if (!scenarioApplies(scenario, routeInfo, env)) {
      continue;
    }
    const name = String(scenario.name || "scenario");
    if (Date.now() >= env.budget.deadlineMs || env.budget.screenshots >= env.budget.maxScreenshots) {
      env.priorityGaps.add(`scenario "${name}" skipped on ${routeInfo.resolvedPath}: budget cap reached`);
      break;
    }
    if (scenario.once) {
      env.ranScenarios.add(name);
    }
    await executeOneScenario(page, scenario, name, routeInfo, env, shots);
  }
  return shots;
}

async function executeOneScenario(page, scenario, name, routeInfo, env, shots) {
  const capture = async (stateName = name) => {
    await waitTwoFrames(page);
    const shot = await saveScreenshot(
      page,
      env.out,
      routeInfo.index,
      routeInfo.resolvedPath,
      stateName,
      env.budget,
      env.usedNames,
    );
    if (shot) {
      shots.push(shot);
    }
    return shot;
  };
  const recordGap = (msg) => {
    env.priorityGaps.add(sanitizeMessage(msg));
  };

  try {
    await scenario.run({
      page,
      routePath: routeInfo.resolvedPath,
      pattern: routeInfo.pattern,
      capture,
      recordGap,
    });
  } catch (err) {
    const detail = sanitizeMessage(err?.message ?? String(err));
    env.priorityGaps.add(`scenario "${name}" failed on ${routeInfo.resolvedPath}: ${detail}`);
  }

  await dismissOpenOverlay(page, routeInfo.resolvedPath, env.gaps);
  const afterPath = normalizeRoutePath(await page.evaluate(() => window.location.pathname));
  if (afterPath !== routeInfo.resolvedPath) {
    await returnToRoute(page, routeInfo, env.budget, env.gaps);
  }
}

function buildCapturedReason(item, apiFailures) {
  const parts = [];
  if (item.pattern !== item.resolvedPath) {
    parts.push(`materialized from ${item.pattern}`);
  }
  if (apiFailures.length > 0) {
    parts.push(`partial: mock API failed on ${apiFailures.join(", ")}`);
  }
  return parts.join("; ");
}

async function visitRouteItem(page, item, cursor, env) {
  if (item.isWildcard) {
    return classifyWildcardRoute(item);
  }

  const budgetReason = checkBudgetSkip(item, env.budget);
  if (budgetReason) {
    return {
      path: item.resolvedPath,
      source: item.source,
      status: "skipped",
      reason: budgetReason,
      states: [],
    };
  }

  env.budget.routesAttempted += 1;
  env.runtimeState.httpStatus = 200;
  env.runtimeState.pageErrors = [];
  env.runtimeState.consoleErrors = [];
  env.runtimeState.apiCalls = [];
  env.networkTracker.routeApiCalls = env.runtimeState.apiCalls;
  await page.setViewportSize(VIEWPORTS.desktop);

  const targetUrl = new URL(item.resolvedPath, env.baseOrigin).toString();
  try {
    const navResponse = await page.goto(targetUrl, {
      waitUntil: "networkidle",
      timeout: env.budget.routeTimeoutMs,
    });
    env.runtimeState.httpStatus = navResponse ? navResponse.status() : 200;
  } catch (err) {
    const msg = sanitizeMessage(err?.message ?? String(err));
    env.priorityGaps.add(`navigation failed on ${item.resolvedPath}: ${msg}`);
    return {
      path: item.resolvedPath,
      source: item.source,
      status: "failed",
      reason: `navigation failed: ${msg}`,
      states: [],
    };
  }

  await waitForScreenSettle(page, env.budget.settleTimeoutMs);
  const snapshot = await inspectScreenSnapshot(page);
  const verdict = classifyScreen(
    snapshot,
    item.resolvedPath,
    env.runtimeState,
    env.sessionFlags.seenLoginScreen,
  );

  if (verdict.gap) {
    env.priorityGaps.add(verdict.gap);
  }

  if (verdict.status !== "captured") {
    if (verdict.redirectTarget) {
      enqueueDiscoveredRoute(
        verdict.redirectTarget,
        "discovered:redirect",
        env.seenResolved,
        env.queue,
      );
    }
    const failedStates = [];
    if (verdict.preserveErrorCapture) {
      const errShot = await saveScreenshot(
        page,
        env.out,
        cursor + 1,
        item.resolvedPath,
        "unavailable",
        env.budget,
        env.usedNames,
      );
      if (errShot) {
        failedStates.push(errShot);
      }
    }
    return {
      path: item.resolvedPath,
      source: item.source,
      status: verdict.status,
      reason: verdict.reason,
      states: failedStates,
    };
  }

  if (verdict.isLoginScreen) {
    env.sessionFlags.seenLoginScreen = true;
  }

  const initialApiFailures = summarizeApiFailures(env.runtimeState.apiCalls);
  if (initialApiFailures.length > 0) {
    env.priorityGaps.add(
      `partial route ${item.resolvedPath}: mock API failed on ${initialApiFailures.join(", ")}`,
    );
  }

  for (const consoleErr of env.runtimeState.consoleErrors.slice(0, 2)) {
    env.gaps.add(`console error on ${item.resolvedPath}: ${sanitizeMessage(consoleErr)}`);
  }

  const routeStates = [];
  const desktopShot = await saveScreenshot(
    page,
    env.out,
    cursor + 1,
    item.resolvedPath,
    "desktop",
    env.budget,
    env.usedNames,
  );
  if (desktopShot) {
    routeStates.push(desktopShot);
  }

  const discoveredLinks = new Set(await discoverSameOriginLinks(page, env.baseOrigin));

  if (!verdict.isLoginScreen) {
    const routeInfo = {
      index: cursor + 1,
      pattern: item.pattern,
      resolvedPath: item.resolvedPath,
      baseUrl: env.baseOrigin,
    };
    const scenarioShots = await runProfileScenarios(page, routeInfo, env);
    for (const shot of scenarioShots) {
      routeStates.push(shot);
    }
    const controlShots = await exploreRouteControls(
      page,
      routeInfo,
      env.out,
      env.budget,
      env.usedNames,
      env.runtimeState,
      discoveredLinks,
      env.gaps,
      env.rng,
    );
    for (const shot of controlShots) {
      routeStates.push(shot);
    }
  }

  const mobileShot = await captureMobileState(
    page,
    cursor + 1,
    item.resolvedPath,
    env.out,
    env.budget,
    env.usedNames,
    env.gaps,
  );
  if (mobileShot) {
    routeStates.push(mobileShot);
  }

  for (const rawLink of discoveredLinks) {
    enqueueDiscoveredRoute(rawLink, "discovered:link", env.seenResolved, env.queue);
  }

  return {
    path: item.resolvedPath,
    source: item.source,
    status: "captured",
    reason: buildCapturedReason(item, initialApiFailures),
    states: routeStates,
  };
}

function validateExploreInput({ root, baseUrl, out, profile, executablePath }) {
  if (!root || typeof root !== "string" || !fs.existsSync(root)) {
    throw new Error(`Invalid root directory: ${String(root)}`);
  }
  if (!baseUrl || typeof baseUrl !== "string") {
    throw new Error(`Invalid baseUrl: ${String(baseUrl)}`);
  }
  const parsedBase = new URL(baseUrl);
  if (!out || typeof out !== "string") {
    throw new Error(`Invalid out directory: ${String(out)}`);
  }
  if (!fs.existsSync(executablePath)) {
    throw new Error(`Chromium executable not found at ${executablePath}`);
  }
  if (!profile || typeof profile !== "string") {
    throw new Error(`Invalid coverage profile: ${String(profile)}`);
  }
  return parsedBase;
}

export async function explore(options) {
  const {
    root,
    baseUrl,
    out,
    profile = "generic",
    executablePath = DEFAULT_EXECUTABLE_PATH,
    maxTimeMs = DEFAULT_BUDGET.maxTimeMs,
    maxRoutes = DEFAULT_BUDGET.maxRoutes,
    maxScreenshots = DEFAULT_BUDGET.maxScreenshots,
    maxControlsPerRoute = DEFAULT_BUDGET.maxControlsPerRoute,
    routeTimeoutMs = DEFAULT_BUDGET.routeTimeoutMs,
    settleTimeoutMs = DEFAULT_BUDGET.settleTimeoutMs,
    seed = DEFAULT_BUDGET.seed,
  } = options ?? {};

  const parsedBase = validateExploreInput({ root, baseUrl, out, profile, executablePath });
  const profileHandler = await loadMockProfile(profile);

  fs.mkdirSync(out, { recursive: true });
  const startedAt = new Date().toISOString();
  const sourceFingerprint = computeSourceFingerprint(root);

  const collected = collectRoutes(root);
  const priorityGaps = new Set(collected.warnings.map(sanitizeMessage));
  const gaps = new Set();
  const { queue, seenResolved } = buildInitialRouteQueue(
    collected.routes,
    profileHandler.params,
    gaps,
  );

  const budget = {
    deadlineMs: Date.now() + maxTimeMs,
    maxRoutes,
    maxScreenshots,
    maxControlsPerRoute,
    routeTimeoutMs,
    settleTimeoutMs,
    routesAttempted: 0,
    screenshots: 0,
    hitTimeCap: false,
    hitRouteCap: false,
    hitScreenshotCap: false,
  };

  const reportRoutes = [];
  const networkTracker = { apiErrors: [], routeApiCalls: null };

  const browser = await chromium.launch({
    executablePath,
    headless: true,
    args: ["--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"],
  });

  try {
    const context = await browser.newContext({
      viewport: VIEWPORTS.desktop,
      reducedMotion: "reduce",
      ignoreHTTPSErrors: true,
    });
    await installNetworkInterception(context, parsedBase.origin, profileHandler, networkTracker);
    const page = await context.newPage();

    const runtimeState = { httpStatus: 200, pageErrors: [], consoleErrors: [], apiCalls: [] };
    page.on("pageerror", (err) => {
      runtimeState.pageErrors.push(err?.message ?? String(err));
    });
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        runtimeState.consoleErrors.push(msg.text());
      }
    });

    const env = {
      baseOrigin: parsedBase.origin,
      out,
      budget,
      priorityGaps,
      gaps,
      queue,
      seenResolved,
      runtimeState,
      networkTracker,
      profileHandler,
      ranScenarios: new Set(),
      usedNames: new Set(),
      rng: createSeededRng(seed),
      sessionFlags: { seenLoginScreen: false },
    };

    for (let cursor = 0; cursor < queue.length; cursor += 1) {
      const routeResult = await visitRouteItem(page, queue[cursor], cursor, env);
      reportRoutes.push(routeResult);
    }
  } finally {
    await browser.close();
  }

  if (budget.hitTimeCap) {
    priorityGaps.add("budget cap reached: maxTimeMs exhausted before all routes completed");
  }
  if (budget.hitRouteCap) {
    priorityGaps.add(`budget cap reached: maxRoutes (${budget.maxRoutes}) capped exploration`);
  }
  if (budget.hitScreenshotCap) {
    priorityGaps.add(`budget cap reached: maxScreenshots (${budget.maxScreenshots}) capped screenshots`);
  }
  for (const apiErr of networkTracker.apiErrors) {
    priorityGaps.add(sanitizeMessage(apiErr));
  }

  const orderedGaps = [...new Set([...priorityGaps, ...gaps])].slice(0, MAX_GAPS);
  return {
    version: 1,
    engine: "flashwright",
    profile,
    scope: "working-copy",
    startedAt,
    sourceFingerprint,
    routes: reportRoutes,
    gaps: orderedGaps,
  };
}
