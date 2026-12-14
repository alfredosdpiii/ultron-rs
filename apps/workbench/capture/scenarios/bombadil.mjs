import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { fileURLToPath } from "node:url";

import { createOpenmouth } from "./openmouth.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const TRACE_FILENAME = "trace.bombadil";
const MAX_BODY_BYTES = 1024 * 1024;
const MAX_TRACE_BYTES = 64 * 1024 * 1024;
const STATUS = Object.freeze({
  PASSED: "passed",
  VIOLATED: "violated",
  INCONCLUSIVE: "inconclusive",
  ERROR: "error",
});
const ALLOWED_PROFILES = new Set(["openmouth", "generic"]);
const VALID_TOP_STATUSES = new Set([STATUS.PASSED, STATUS.VIOLATED, STATUS.INCONCLUSIVE, STATUS.ERROR]);
const VALID_PROP_STATUSES = new Set([STATUS.PASSED, STATUS.VIOLATED, STATUS.INCONCLUSIVE]);
const GENERIC_API_RE = /^\/(?:api|v\d+|trpc|graphql|rpc|rest|auth)(?:\/|$)/i;
const OPENMOUTH_API_RE = /^\/api(?:\/|$)/;

const SPEC_DEFINITIONS = {
  openmouth: {
    relPath: path.join("specs", "openmouth.ts"),
    declaredProperties: [
      "noUncaughtExceptions",
      "noUnhandledPromiseRejections",
      "noReactCrashPage",
      "noNanOrInfinityTotals",
      "paymentTotalsFinite",
      "appRendersContent",
    ],
  },
  generic: {
    relPath: path.join("specs", "generic.ts"),
    declaredProperties: [
      "noUncaughtExceptions",
      "noUnhandledPromiseRejections",
      "noReactCrashPage",
      "noNanOrInfinityTotals",
      "appRendersContent",
    ],
  },
};

export function resolveBombadilBin(opts = {}) {
  const env = opts.env ?? process.env;
  const candidate = opts.bombadilBin || env.ULTRON_BOMBADIL_BIN;
  if (!candidate) {
    throw new Error("ULTRON_BOMBADIL_BIN is not set; refusing to download or install bombadil");
  }
  if (!path.isAbsolute(candidate)) {
    throw new Error(`ULTRON_BOMBADIL_BIN must be an absolute path: ${candidate}`);
  }
  if (!fs.existsSync(candidate)) {
    throw new Error(`bombadil binary does not exist: ${candidate}`);
  }
  const real = fs.realpathSync(candidate);
  if (!fs.statSync(real).isFile()) {
    throw new Error(`bombadil binary is not a regular file: ${real}`);
  }
  try {
    fs.accessSync(real, fs.constants.X_OK);
  } catch (err) {
    throw new Error(`bombadil binary is not executable: ${real}`, { cause: err });
  }
  return real;
}

export function selectSpecInfo(profile, baseDir = HERE) {
  if (!Object.hasOwn(SPEC_DEFINITIONS, profile)) {
    throw new Error(`unsupported properties profile: ${String(profile)}`);
  }
  const def = SPEC_DEFINITIONS[profile];
  return {
    specPath: path.join(baseDir, def.relPath),
    declaredProperties: [...def.declaredProperties],
  };
}

function createGenericApiBackend() {
  return {
    respond(method, target) {
      const verb = String(method || "GET").toUpperCase();
      const isMutation = verb !== "GET" && verb !== "HEAD";
      const sample = { id: "1", name: "Sample", status: "active", total: 0 };
      return {
        status: isMutation ? 201 : 200,
        json: {
          ok: true,
          path: target,
          data: isMutation ? sample : [sample],
          items: [sample],
          results: [sample],
          total: 1,
        },
      };
    },
  };
}

function readRequestBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    req.on("data", (chunk) => {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      total += buf.length;
      if (total > MAX_BODY_BYTES) {
        reject(new Error("request body exceeds limit"));
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function tryParseJson(rawText) {
  try {
    return { ok: true, value: JSON.parse(rawText) };
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : "invalid JSON" };
  }
}

function sendMockResponse(res, result) {
  const status = Number.isInteger(result.status) ? result.status : 200;
  const extraHeaders = result.headers && typeof result.headers === "object" ? result.headers : {};
  const payload = result.json !== undefined ? result.json : result.body === undefined ? null : result.body;
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    ...extraHeaders,
  });
  res.end(JSON.stringify(payload));
}

function dispatchMockBody(backend, method, rawUrl, rawText, res) {
  const trimmed = rawText.trim();
  if (!trimmed) {
    sendMockResponse(res, backend.respond(method, rawUrl, {}));
    return;
  }
  const parsed = tryParseJson(trimmed);
  if (!parsed.ok) {
    sendMockResponse(res, { status: 400, json: { error: `invalid JSON body: ${parsed.error}` } });
    return;
  }
  sendMockResponse(res, backend.respond(method, rawUrl, parsed.value));
}

export function createApiMockMiddleware(profile) {
  if (!ALLOWED_PROFILES.has(profile)) {
    throw new Error(`unsupported API mock profile: ${String(profile)}`);
  }
  const backend = profile === "openmouth" ? createOpenmouth() : createGenericApiBackend();
  const pathMatcher = profile === "openmouth" ? OPENMOUTH_API_RE : GENERIC_API_RE;

  return function apiMockMiddleware(req, res, next) {
    const rawUrl = req.url || "/";
    const qIdx = rawUrl.indexOf("?");
    const pathname = qIdx >= 0 ? rawUrl.slice(0, qIdx) : rawUrl;
    if (!pathMatcher.test(pathname)) {
      next();
      return;
    }

    const method = (req.method || "GET").toUpperCase();
    const readBody = method !== "GET" && method !== "HEAD" ? readRequestBody(req) : Promise.resolve("");
    readBody
      .then((raw) => dispatchMockBody(backend, method, rawUrl, raw, res))
      .catch((err) => {
        const msg = err instanceof Error ? err.message : "mock API request failed";
        sendMockResponse(res, { status: 400, json: { error: msg } });
      });
  };
}

export function createApiMockPlugin(profile) {
  const middleware = createApiMockMiddleware(profile);
  return {
    name: "ultron-bombadil-api-mock",
    enforce: "pre",
    configResolved(resolvedConfig) {
      if (resolvedConfig && resolvedConfig.server && "proxy" in resolvedConfig.server) {
        resolvedConfig.server.proxy = undefined;
      }
    },
    configureServer(server) {
      server.middlewares.use(middleware);
    },
  };
}

function extractFingerprintLabel(payload) {
  if (!payload || typeof payload !== "object") return null;
  const fp = payload.fingerprint;
  if (!fp || typeof fp !== "object") return null;
  return fp.text_content || fp.id || fp.tag || null;
}

function summarizeAction(action) {
  if (action === null || action === undefined) return "initial";
  if (typeof action === "string") return action;
  if (typeof action !== "object") return "action";

  const [kind] = Object.keys(action);
  if (!kind) return "action";
  const payload = action[kind];
  if (kind === "Custom" && payload && typeof payload.name === "string") {
    return `Custom(${payload.name})`;
  }
  const label = extractFingerprintLabel(payload);
  return label ? `${kind}(${String(label).slice(0, 40)})` : kind;
}

function summarizeViolationDetail(entry, stateIndex, action) {
  const actionLabel = summarizeAction(action);
  const body = entry && typeof entry === "object" ? entry.violation : null;
  if (!body || typeof body !== "object") {
    return `violated at state ${stateIndex} after ${actionLabel}`;
  }
  const text = JSON.stringify(body);
  const condMatch = text.match(/"condition":"([^"]{1,140})"/);
  const reason = condMatch ? condMatch[1] : text.slice(0, 140);
  return `violated at state ${stateIndex} after ${actionLabel}: ${reason}`;
}

const VISIT_PAYMENT_TEXT_RE =
  /\b(treatment plans & payments|total payments this visit|payment amount)\b/i;

function hasNonEmptyText(value) {
  return typeof value === "string" && value.trim().length > 0;
}

function indexSnapshots(snapshots) {
  const map = Object.create(null);
  if (!Array.isArray(snapshots)) return map;
  for (const snap of snapshots) {
    if (snap && typeof snap.name === "string") {
      map[snap.name] = snap.value;
    }
  }
  return map;
}

function isRenderedSnapshot(snaps) {
  if (typeof snaps.isAppMounted === "boolean") return snaps.isAppMounted;
  if (typeof snaps.hasRendered === "boolean") return snaps.hasRendered;
  return hasNonEmptyText(snaps.bodyText);
}

function isVisitPaymentSnapshot(snaps) {
  return (
    isRenderedSnapshot(snaps) &&
    snaps.hasPaymentInput === true &&
    hasNonEmptyText(snaps.paymentPanelText) &&
    VISIT_PAYMENT_TEXT_RE.test(snaps.paymentPanelText)
  );
}

const PROPERTY_OBSERVERS = Object.freeze({
  noUncaughtExceptions: (snaps) => isRenderedSnapshot(snaps),
  noUnhandledPromiseRejections: (snaps) => isRenderedSnapshot(snaps),
  noReactCrashPage: (snaps) => isRenderedSnapshot(snaps),
  noNanOrInfinityTotals: (snaps) => isRenderedSnapshot(snaps) && hasNonEmptyText(snaps.bodyText),
  appRendersContent: (snaps) => isRenderedSnapshot(snaps) && snaps.hasViteErrorOverlay !== true,
  paymentTotalsFinite: (snaps) => isVisitPaymentSnapshot(snaps),
});

function recordObservedSnapshots(snaps, summary) {
  if (isRenderedSnapshot(snaps)) summary.renderedStates += 1;
  for (const [propName, predicate] of Object.entries(PROPERTY_OBSERVERS)) {
    if (predicate(snaps)) {
      summary.observedByProperty.set(propName, (summary.observedByProperty.get(propName) ?? 0) + 1);
    }
  }
}

function recordTraceViolations(violations, stateIndex, action, violationsByProperty) {
  if (!Array.isArray(violations)) return;
  for (const entry of violations) {
    const name = entry && typeof entry.name === "string" && entry.name ? entry.name : "unnamed_property";
    const existing = violationsByProperty.get(name);
    if (existing) {
      existing.count += 1;
    } else {
      violationsByProperty.set(name, {
        count: 1,
        firstDetail: summarizeViolationDetail(entry, stateIndex, action),
      });
    }
  }
}

function accumulateTraceRecord(summary, record) {
  if (!record.metadata || typeof record.metadata !== "object") return;
  const meta = record.metadata;
  const stateIndex = Number.isInteger(record.index) ? record.index : summary.statesCount;
  summary.statesCount += 1;
  if (meta.action !== null && meta.action !== undefined) summary.actionsCount += 1;
  if (Array.isArray(meta.snapshots) && meta.snapshots.length > 0) {
    summary.snapshotStates += 1;
    recordObservedSnapshots(indexSnapshots(meta.snapshots), summary);
  }
  recordTraceViolations(meta.violations, stateIndex, meta.action, summary.violationsByProperty);
}

function createTraceSummary() {
  return {
    statesCount: 0,
    actionsCount: 0,
    snapshotStates: 0,
    renderedStates: 0,
    parseErrors: 0,
    observedByProperty: new Map(),
    violationsByProperty: new Map(),
  };
}

function feedTraceLine(summary, rawLine) {
  const line = String(rawLine ?? "").trim();
  if (!line) return;
  const parsed = tryParseJson(line);
  if (!parsed.ok || !parsed.value || typeof parsed.value !== "object" || Array.isArray(parsed.value)) {
    summary.parseErrors += 1;
    return;
  }
  const meta = parsed.value.metadata;
  if (meta !== undefined && meta !== null && typeof meta !== "object") {
    summary.parseErrors += 1;
    return;
  }
  accumulateTraceRecord(summary, parsed.value);
}

export function parseTraceJsonl(jsonlText) {
  const summary = createTraceSummary();
  for (const line of String(jsonlText ?? "").split(/\r?\n/)) {
    feedTraceLine(summary, line);
  }
  return summary;
}

function trimDiagnostic(text, maxLen = 400) {
  const cleaned = String(text ?? "").replace(/\s+/g, " ").trim();
  if (!cleaned) return "";
  return cleaned.length > maxLen ? `${cleaned.slice(0, maxLen)}...` : cleaned;
}

function collectPropertyNames(declaredProperties, violationsByProperty) {
  const names = [...declaredProperties];
  for (const violatedName of violationsByProperty.keys()) {
    if (!names.includes(violatedName)) names.push(violatedName);
  }
  return names;
}

function reportEnvelope(profile, status, actions, properties, trace, notes) {
  return {
    version: 1,
    engine: "bombadil",
    profile,
    scope: "working-copy",
    status,
    actions,
    properties,
    trace,
    notes,
  };
}

function uniformReport({ profile, status, actions, names, propStatus, detail, trace, notes }) {
  const properties = names.map((name) => ({ name, status: propStatus, detail }));
  return reportEnvelope(profile, status, actions, properties, trace, notes);
}

function observedCountForProperty(name, parsed) {
  if (Object.hasOwn(PROPERTY_OBSERVERS, name)) {
    return parsed.observedByProperty.get(name) ?? 0;
  }
  return parsed.renderedStates;
}

function unexercisedReason(name) {
  if (name === "paymentTotalsFinite") {
    return "no visible visit payment input with visit payment panel text observed";
  }
  return "no rendered UI state observed";
}

function evaluatePropertyEntry(name, parsed, hasBaseEvidence) {
  const hit = parsed.violationsByProperty.get(name);
  if (hit) {
    const suffix = hit.count > 1 ? ` (${hit.count} occurrences)` : "";
    return { name, status: STATUS.VIOLATED, detail: `${hit.firstDetail}${suffix}` };
  }
  const observed = observedCountForProperty(name, parsed);
  if (!hasBaseEvidence) {
    return {
      name,
      status: STATUS.INCONCLUSIVE,
      detail: `insufficient trace evidence (${observed}/${parsed.statesCount} observed states, ${parsed.actionsCount} actions)`,
    };
  }
  if (observed === 0) {
    return {
      name,
      status: STATUS.INCONCLUSIVE,
      detail: `unexercised (${observed}/${parsed.statesCount} observed states: ${unexercisedReason(name)})`,
    };
  }
  return {
    name,
    status: STATUS.PASSED,
    detail: `held across ${observed}/${parsed.statesCount} observed states (${parsed.actionsCount} actions)`,
  };
}

function evaluateProperties(names, parsed, hasBaseEvidence) {
  return names.map((name) => evaluatePropertyEntry(name, parsed, hasBaseEvidence));
}

function missingEvidenceReason(parsed, hasTraceFile) {
  if (parsed.actionsCount === 0) {
    return "zero actions executed; refusing to report passed without observed exploration";
  }
  if (!hasTraceFile) {
    return "trace file missing; refusing to report passed without trace evidence";
  }
  return "trace contained no observed state snapshots";
}

function buildViolatedReport({ profile, names, parsed, hasEvidence, trace, notes, stdout, stderr }) {
  const properties = evaluateProperties(names, parsed, hasEvidence);
  if (parsed.violationsByProperty.size === 0) {
    const diag = trimDiagnostic(stderr || stdout);
    notes.push("bombadil exited with code 2 (violation) but trace contained no violation entries");
    if (diag) notes.push(diag);
    properties.push({ name: "bombadil_violation", status: STATUS.VIOLATED, detail: diag || "exit code 2" });
  }
  return reportEnvelope(profile, STATUS.VIOLATED, parsed.actionsCount, properties, trace, notes);
}

function collectTraceNotes(extraNotes, parsed, traceTruncated, traceIncomplete) {
  const notes = [...extraNotes];
  if (traceTruncated) notes.push("trace output was truncated; refusing to report passed on partial trace");
  if (traceIncomplete && !notes.some((n) => n.includes("decode trace.bombadil"))) {
    notes.push("trace decoding failed; refusing to report passed on partial trace");
  }
  if (parsed.parseErrors > 0) {
    notes.push(`malformed trace JSON: ${parsed.parseErrors} invalid line(s); refusing to report passed`);
  }
  return notes;
}

function buildZeroExitReport({ profile, names, parsed, hasEvidence, traceDefective, hasTraceFile, trace, notes }) {
  if (traceDefective) {
    return reportEnvelope(profile, STATUS.INCONCLUSIVE, parsed.actionsCount, evaluateProperties(names, parsed, false), trace, notes);
  }
  if (!hasEvidence) {
    notes.push(missingEvidenceReason(parsed, hasTraceFile));
    return reportEnvelope(profile, STATUS.INCONCLUSIVE, parsed.actionsCount, evaluateProperties(names, parsed, false), trace, notes);
  }
  const properties = evaluateProperties(names, parsed, true);
  const unexercised = properties.filter((p) => p.status !== STATUS.PASSED).map((p) => p.name);
  if (unexercised.length > 0) {
    notes.push(`fail-closed inconclusive: unexercised properties (${unexercised.join(", ")})`);
    return reportEnvelope(profile, STATUS.INCONCLUSIVE, parsed.actionsCount, properties, trace, notes);
  }
  return reportEnvelope(profile, STATUS.PASSED, parsed.actionsCount, properties, trace, notes);
}

export function buildPropertiesReport({
  profile,
  exitCode,
  stdout = "",
  stderr = "",
  traceJsonl = "",
  parsedTrace = null,
  traceTruncated = false,
  traceIncomplete = false,
  declaredProperties = [],
  hasTraceFile = false,
  extraNotes = [],
}) {
  if (!ALLOWED_PROFILES.has(profile)) {
    throw new Error(`unsupported properties profile: ${String(profile)}`);
  }

  const parsed = parsedTrace ?? parseTraceJsonl(traceJsonl);
  const traceDefective = Boolean(traceTruncated || traceIncomplete || parsed.parseErrors > 0);
  const notes = collectTraceNotes(extraNotes, parsed, traceTruncated, traceIncomplete);
  const trace = hasTraceFile ? TRACE_FILENAME : null;
  const names = collectPropertyNames(declaredProperties, parsed.violationsByProperty);
  const hasEvidence = parsed.statesCount > 0 && parsed.actionsCount > 0 && parsed.snapshotStates > 0 && hasTraceFile;

  if (exitCode === 2 || parsed.violationsByProperty.size > 0) {
    return buildViolatedReport({ profile, names, parsed, hasEvidence: hasEvidence && !traceDefective, trace, notes, stdout, stderr });
  }
  if (exitCode !== 0) {
    const diag = trimDiagnostic(stderr || stdout);
    notes.push(`bombadil exited with code ${String(exitCode)}${diag ? `: ${diag}` : ""}`);
    return uniformReport({
      profile,
      status: STATUS.ERROR,
      actions: parsed.actionsCount,
      names,
      propStatus: STATUS.INCONCLUSIVE,
      detail: `run errored (exit code ${String(exitCode)})`,
      trace,
      notes,
    });
  }
  return buildZeroExitReport({ profile, names, parsed, hasEvidence, traceDefective, hasTraceFile, trace, notes });
}

export function buildErrorPropertiesReport(profile, message, extraNotes = []) {
  const safeProfile = ALLOWED_PROFILES.has(profile) ? profile : "generic";
  return uniformReport({
    profile: safeProfile,
    status: STATUS.ERROR,
    actions: 0,
    names: selectSpecInfo(safeProfile).declaredProperties,
    propStatus: STATUS.INCONCLUSIVE,
    detail: "not evaluated due to runner error",
    trace: null,
    notes: [trimDiagnostic(message) || "property runner failed", ...extraNotes],
  });
}

function readValidTrace(scratchOut, traceName) {
  if (traceName !== TRACE_FILENAME) return null;
  const full = path.join(scratchOut, traceName);
  if (!fs.existsSync(full)) return null;
  const stat = fs.lstatSync(full);
  if (!stat.isFile() || stat.size === 0 || stat.size > MAX_TRACE_BYTES) return null;
  return fs.readFileSync(full);
}

function copyTraceIfValid(rawTrace, scratchOut, finalOut, notes) {
  if (rawTrace === null || rawTrace === undefined) return null;
  const bytes = readValidTrace(scratchOut, rawTrace);
  if (!bytes) {
    notes.push("rejected missing, empty, or non-regular trace.bombadil from sandbox");
    return null;
  }
  const dest = path.join(finalOut, TRACE_FILENAME);
  const tmp = path.join(finalOut, `.${TRACE_FILENAME}.${process.pid}.tmp`);
  fs.writeFileSync(tmp, bytes);
  fs.renameSync(tmp, dest);
  return TRACE_FILENAME;
}

function sanitizeProperties(rawProperties) {
  return rawProperties
    .filter((entry) => entry && typeof entry.name === "string" && entry.name.trim())
    .map((entry) => ({
      name: entry.name.trim(),
      status: VALID_PROP_STATUSES.has(entry.status) ? entry.status : STATUS.INCONCLUSIVE,
      detail: typeof entry.detail === "string" ? entry.detail : "",
    }));
}

export function finalizePropertiesReport(rawReport, { scratchOut, finalOut, profile, extraNotes = [] }) {
  if (!rawReport || typeof rawReport !== "object" || !Array.isArray(rawReport.properties)) {
    throw new Error("sandbox returned a malformed properties report");
  }
  fs.mkdirSync(finalOut, { recursive: true });

  const notes = [
    ...(Array.isArray(rawReport.notes) ? rawReport.notes.filter((n) => typeof n === "string" && n) : []),
    ...extraNotes,
  ];
  const actions = Number.isInteger(rawReport.actions) && rawReport.actions >= 0 ? rawReport.actions : 0;
  const trace = copyTraceIfValid(rawReport.trace, scratchOut, finalOut, notes);
  let properties = sanitizeProperties(rawReport.properties);
  let status = VALID_TOP_STATUSES.has(rawReport.status) ? rawReport.status : STATUS.ERROR;

  const passedLacksEvidence =
    actions === 0 || !trace || properties.length === 0 || properties.some((p) => p.status !== STATUS.PASSED);
  if (status === STATUS.PASSED && passedLacksEvidence) {
    status = STATUS.INCONCLUSIVE;
    notes.push("demoted passed status to inconclusive because verified trace or nonzero action evidence was incomplete");
    properties = properties.map((p) => (p.status === STATUS.PASSED ? { ...p, status: STATUS.INCONCLUSIVE } : p));
  }

  return reportEnvelope(profile, status, actions, properties, trace, notes);
}

function isExecutableFile(filePath) {
  if (!fs.existsSync(filePath)) return false;
  try {
    fs.accessSync(filePath, fs.constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

export function resolveSandboxChromeBin() {
  if (fs.existsSync("/browsers")) {
    const chromiumDirs = fs.readdirSync("/browsers").filter((e) => e.startsWith("chromium-")).sort();
    for (const dir of chromiumDirs) {
      const candidate = path.join("/browsers", dir, "chrome-linux64", "chrome");
      if (isExecutableFile(candidate)) return candidate;
    }
  }
  for (const sysChrome of ["/usr/bin/chromium", "/usr/bin/google-chrome", "/usr/bin/chromium-browser"]) {
    if (isExecutableFile(sysChrome)) return sysChrome;
  }
  return null;
}

function createCappedCollector(maxBytes) {
  const chunks = [];
  let len = 0;
  let truncated = false;
  return {
    push(chunk) {
      const remaining = maxBytes - len;
      if (remaining <= 0) {
        if (chunk.length > 0) truncated = true;
        return;
      }
      if (chunk.length > remaining) {
        chunks.push(chunk.subarray(0, remaining));
        len += remaining;
        truncated = true;
        return;
      }
      chunks.push(chunk);
      len += chunk.length;
    },
    text: () => Buffer.concat(chunks).toString("utf8"),
    truncated: () => truncated,
  };
}

export function execAsync(bin, args, env, maxBytes = 16 * 1024 * 1024) {
  return new Promise((resolve) => {
    const child = spawn(bin, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    const out = createCappedCollector(maxBytes);
    const err = createCappedCollector(maxBytes);
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      resolve(result);
    };

    child.stdout.on("data", (chunk) => out.push(chunk));
    child.stderr.on("data", (chunk) => err.push(chunk));
    child.on("error", (error) => {
      finish({ status: null, signal: null, stdout: "", stderr: "", stdoutTruncated: false, stderrTruncated: false, error });
    });
    child.on("close", (status, signal) => {
      finish({
        status,
        signal,
        stdout: out.text(),
        stderr: err.text(),
        stdoutTruncated: out.truncated(),
        stderrTruncated: err.truncated(),
        error: null,
      });
    });
  });
}

function createLineFeeder(summary) {
  const decoder = new StringDecoder("utf8");
  let carry = "";
  return {
    push(chunk) {
      const parts = (carry + decoder.write(chunk)).split(/\r?\n/);
      carry = parts.pop() ?? "";
      for (const line of parts) feedTraceLine(summary, line);
    },
    end() {
      const tail = carry + decoder.end();
      if (tail) feedTraceLine(summary, tail);
    },
  };
}

function streamTraceDecode(bin, args, env, maxStderrBytes = 1024 * 1024) {
  return new Promise((resolve) => {
    const child = spawn(bin, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    const summary = createTraceSummary();
    const lines = createLineFeeder(summary);
    const err = createCappedCollector(maxStderrBytes);
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      resolve(result);
    };

    child.stdout.on("data", (chunk) => lines.push(chunk));
    child.stderr.on("data", (chunk) => err.push(chunk));
    child.on("error", (error) => finish({ status: null, signal: null, parsedTrace: summary, stderr: err.text(), error }));
    child.on("close", (status, signal) => {
      lines.end();
      finish({ status, signal, parsedTrace: summary, stderr: err.text(), error: null });
    });
  });
}

export async function readTraceFromSandbox(bombadilBin, tracePath, env, extraNotes) {
  const hasTrace = fs.existsSync(tracePath) && fs.lstatSync(tracePath).isFile() && fs.lstatSync(tracePath).size > 0;
  if (!hasTrace) return { hasTraceFile: false, parsedTrace: createTraceSummary(), traceIncomplete: false };

  const traceRead = await streamTraceDecode(bombadilBin, ["trace", "--json", tracePath], env);
  if (traceRead.error || traceRead.status !== 0 || traceRead.signal) {
    const readErr = traceRead.stderr || (traceRead.error ? traceRead.error.message : `exit ${traceRead.status ?? traceRead.signal}`);
    extraNotes.push(`failed to decode trace.bombadil: ${trimDiagnostic(readErr)}`);
    return { hasTraceFile: true, parsedTrace: traceRead.parsedTrace, traceIncomplete: true };
  }
  return { hasTraceFile: true, parsedTrace: traceRead.parsedTrace, traceIncomplete: false };
}

async function warmupStartUrl(chromeBin, startUrl, env, timeoutMs = 25_000) {
  await new Promise((resolve) => {
    const child = spawn(
      chromeBin,
      ["--headless", "--no-sandbox", "--disable-gpu", "--virtual-time-budget=15000", "--dump-dom", startUrl],
      { env, stdio: "ignore" },
    );
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      resolve();
    }, timeoutMs);
    child.on("error", () => {
      clearTimeout(timer);
      resolve();
    });
    child.on("close", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

export async function runBombadilInSandbox({
  baseUrl,
  profile,
  timeLimitSec = 30,
  outDir = "/out",
  trustedDir = "/trusted/src",
  bombadilBin = "/runtime/bin/bombadil",
}) {
  const { specPath, declaredProperties } = selectSpecInfo(profile, trustedDir);
  if (!fs.existsSync(specPath)) {
    return buildErrorPropertiesReport(profile, `missing bombadil spec file: ${specPath}`);
  }
  const chromeBin = resolveSandboxChromeBin();
  if (!chromeBin) {
    return buildErrorPropertiesReport(profile, "no chromium executable found inside sandbox");
  }

  const tracePath = path.join(outDir, TRACE_FILENAME);
  const env = { ...process.env, CHROME: chromeBin };
  const startUrl = profile === "openmouth" ? `${baseUrl}/dashboard/patients/00000000-0000-4000-8003-000000000001/visits` : baseUrl;
  await warmupStartUrl(chromeBin, startUrl, env);
  const limitArg = `${Math.max(3, Math.floor(timeLimitSec))}s`;
  const runResult = await execAsync(
    bombadilBin,
    ["browser", "test", "--headless", "--no-sandbox", "--time-limit", limitArg, "--output-path", tracePath, "--output-path-overwrite", startUrl, specPath],
    env,
  );
  if (runResult.error) {
    return buildErrorPropertiesReport(profile, `failed to spawn bombadil: ${runResult.error.message}`);
  }

  const extraNotes = [];
  const traceInfo = await readTraceFromSandbox(bombadilBin, tracePath, env, extraNotes);
  return buildPropertiesReport({
    profile,
    exitCode: runResult.status ?? (runResult.signal ? 128 : 1),
    stdout: runResult.stdout || "",
    stderr: runResult.stderr || "",
    parsedTrace: traceInfo.parsedTrace,
    traceIncomplete: traceInfo.traceIncomplete,
    declaredProperties,
    hasTraceFile: traceInfo.hasTraceFile,
    extraNotes,
  });
}
