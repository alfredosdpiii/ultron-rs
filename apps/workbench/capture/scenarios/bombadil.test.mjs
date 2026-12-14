import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, describe, it } from "node:test";
import { Readable } from "node:stream";

import {
  buildPropertiesReport,
  createApiMockMiddleware,
  execAsync,
  finalizePropertiesReport,
  parseTraceJsonl,
  readTraceFromSandbox,
  resolveBombadilBin,
  selectSpecInfo,
} from "./bombadil.mjs";

const scratchDirs = [];

function tempDir(prefix) {
  const dir = fs.mkdtempSync(path.join(process.env.ULTRON_TMPDIR || os.tmpdir(), prefix));
  scratchDirs.push(dir);
  return dir;
}

after(() => {
  for (const dir of scratchDirs) fs.rmSync(dir, { recursive: true, force: true });
});

function traceLine(index, action, violations = [], snapshots = [{ index: 0, name: "bodyText", value: "Clinic", time: 1 }]) {
  return JSON.stringify({
    index,
    metadata: {
      timestamp: 1_700_000_000_000_000 + index * 100_000,
      action,
      state: { url: "http://127.0.0.1:4173/dashboard" },
      snapshots,
      violations,
    },
    payload_bytes: 256,
  });
}

describe("resolveBombadilBin", () => {
  it("resolves an executable binary from explicit option or ULTRON_BOMBADIL_BIN", () => {
    const dir = tempDir("bombadil-bin-");
    const bin = path.join(dir, "bombadil");
    fs.writeFileSync(bin, "#!/bin/sh\nexit 0\n", { mode: 0o755 });

    assert.equal(resolveBombadilBin({ bombadilBin: bin, env: {} }), fs.realpathSync(bin));
    assert.equal(resolveBombadilBin({ env: { ULTRON_BOMBADIL_BIN: bin } }), fs.realpathSync(bin));
  });

  it("rejects missing or non-executable bombadil binary without installing", () => {
    const dir = tempDir("bombadil-nonexec-");
    const file = path.join(dir, "bombadil");
    fs.writeFileSync(file, "not-exec", { mode: 0o644 });

    assert.throws(() => resolveBombadilBin({ env: {} }), /ULTRON_BOMBADIL_BIN/);
    assert.throws(() => resolveBombadilBin({ bombadilBin: file, env: {} }), /executable/i);
  });
});

describe("selectSpecInfo", () => {
  it("maps openmouth and generic profiles to real TypeScript specs with declared properties", () => {
    const om = selectSpecInfo("openmouth");
    const gen = selectSpecInfo("generic");
    assert.ok(om.specPath.endsWith("specs/openmouth.ts"));
    assert.ok(gen.specPath.endsWith("specs/generic.ts"));
    assert.ok(om.declaredProperties.includes("noNanOrInfinityTotals"));
    assert.ok(om.declaredProperties.includes("noReactCrashPage"));
    assert.ok(gen.declaredProperties.includes("noNanOrInfinityTotals"));
    assert.throws(() => selectSpecInfo("unknown"), /unsupported/i);
  });
});

describe("parseTraceJsonl & buildPropertiesReport", () => {
  const declared = ["noUncaughtExceptions", "noReactCrashPage", "noNanOrInfinityTotals", "appRendersContent"];

  it("reports passed only when rc=0, actions > 0, snapshots observed, and zero violations", () => {
    const jsonl = [
      traceLine(0, null),
      traceLine(1, { Click: { point: { x: 10, y: 10 } } }),
      traceLine(2, "Wait"),
    ].join("\n");
    const parsed = parseTraceJsonl(jsonl);
    assert.equal(parsed.statesCount, 3);
    assert.equal(parsed.actionsCount, 2);

    const report = buildPropertiesReport({
      profile: "openmouth",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(report.version, 1);
    assert.equal(report.engine, "bombadil");
    assert.equal(report.profile, "openmouth");
    assert.equal(report.scope, "working-copy");
    assert.equal(report.status, "passed");
    assert.equal(report.actions, 2);
    assert.equal(report.trace, "trace.bombadil");
    assert.equal(report.properties.length, declared.length);
    assert.ok(report.properties.every((p) => p.status === "passed" && p.detail.includes("2 actions")));
  });

  it("never reports passed when zero actions were executed", () => {
    const jsonl = traceLine(0, null);
    const report = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(report.status, "inconclusive");
    assert.equal(report.actions, 0);
    assert.ok(report.properties.every((p) => p.status === "inconclusive"));
    assert.ok(report.notes.some((n) => /zero actions|no actions/i.test(n)));
  });

  it("reports violated when Bombadil exits 2 with a trace violation", () => {
    const violation = {
      name: "noNanOrInfinityTotals",
      violation: {
        Always: {
          violation: {
            False: {
              condition: "() => !NAN_RE.test(bodyText.current)",
            },
          },
        },
      },
    };
    const jsonl = [
      traceLine(0, null),
      traceLine(1, { Click: { fingerprint: { id: "break-btn" } } }, [violation]),
    ].join("\n");

    const report = buildPropertiesReport({
      profile: "generic",
      exitCode: 2,
      traceJsonl: jsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(report.status, "violated");
    assert.equal(report.actions, 1);
    const bad = report.properties.find((p) => p.name === "noNanOrInfinityTotals");
    const good = report.properties.find((p) => p.name === "noReactCrashPage");
    assert.ok(bad, "violated property must be present");
    assert.ok(good, "other declared property must be present");
    assert.equal(bad.status, "violated");
    assert.ok(bad.detail.includes("state 1"));
    assert.equal(good.status, "passed");
  });

  it("reports explicit error when Bombadil exits 1", () => {
    const report = buildPropertiesReport({
      profile: "openmouth",
      exitCode: 1,
      stderr: "Error: browser crashed",
      traceJsonl: "",
      declaredProperties: declared,
      hasTraceFile: false,
    });
    assert.equal(report.status, "error");
    assert.equal(report.trace, null);
    assert.ok(report.notes.some((n) => n.includes("browser crashed")));
  });

  const makeSnaps = (entries) =>
    Object.entries(entries).map(([name, value], index) => ({ index, name, value, time: 1 }));
  const omDeclared = selectSpecInfo("openmouth").declaredProperties;
  const financeSnaps = makeSnaps({
    pathname: "/dashboard/finance",
    bodyText: "Clinic Finance Gross Income PHP 6200.00",
    isAppMounted: true,
    hasViteErrorOverlay: false,
    hasDialog: false,
    hasPaymentInput: false,
    paymentPanelText: "Clinic Finance Gross Income PHP 6200.00",
  });
  const dashSnaps = makeSnaps({
    pathname: "/dashboard",
    bodyText: "Clinic Dashboard",
    isAppMounted: true,
    hasViteErrorOverlay: false,
    hasDialog: false,
    hasPaymentInput: false,
    paymentPanelText: "",
  });
  const visitPaySnaps = makeSnaps({
    pathname: "/dashboard/patients/00000000-0000-4000-8003-000000000001/visits",
    bodyText: "Treatment Plans & Payments Payment Amount Total Payments This Visit: 100.00",
    isAppMounted: true,
    hasViteErrorOverlay: false,
    hasDialog: true,
    hasPaymentInput: true,
    paymentPanelText: "Treatment Plans & Payments Payment Amount Balance: 5000.00 Total Payments This Visit: 100.00",
  });

  it("fails closed on unexercised paymentTotalsFinite when hasPaymentInput is false even with finance text", () => {
    const jsonl = [
      traceLine(0, null, [], financeSnaps),
      traceLine(1, { Custom: { name: "openFinancePage", arguments: [] } }, [], financeSnaps),
      traceLine(2, { Click: { point: { x: 20, y: 20 } } }, [], financeSnaps),
    ].join("\n");
    const report = buildPropertiesReport({
      profile: "openmouth",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: omDeclared,
      hasTraceFile: true,
    });
    const paymentProp = report.properties.find((p) => p.name === "paymentTotalsFinite");
    const crashProp = report.properties.find((p) => p.name === "noReactCrashPage");
    assert.equal(report.status, "inconclusive");
    assert.equal(paymentProp?.status, "inconclusive");
    assert.match(paymentProp?.detail ?? "", /0\/3/);
    assert.equal(crashProp?.status, "passed");
    assert.match(crashProp?.detail ?? "", /3\/3/);
  });

  it("passes paymentTotalsFinite with observed state counts when visible visit payment input and text are seen", () => {
    const jsonl = [
      traceLine(0, null, [], dashSnaps),
      traceLine(1, { Custom: { name: "openVisitPaymentDialog", arguments: [] } }, [], visitPaySnaps),
      traceLine(2, { Custom: { name: "enterPaymentAmount", arguments: ["100"] } }, [], visitPaySnaps),
    ].join("\n");
    const report = buildPropertiesReport({
      profile: "openmouth",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: omDeclared,
      hasTraceFile: true,
    });
    const paymentProp = report.properties.find((p) => p.name === "paymentTotalsFinite");
    assert.equal(report.status, "passed");
    assert.equal(paymentProp?.status, "passed");
    assert.match(paymentProp?.detail ?? "", /2\/3/);
  });

  it("refuses to treat empty unmounted UI states as passing evidence", () => {
    const emptySnaps = makeSnaps({ bodyText: "   ", hasRendered: false, hasViteErrorOverlay: false });
    const jsonl = [
      traceLine(0, null, [], emptySnaps),
      traceLine(1, "Wait", [], emptySnaps),
      traceLine(2, "Wait", [], emptySnaps),
    ].join("\n");
    const report = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(report.status, "inconclusive");
    assert.ok(report.properties.every((p) => p.status === "inconclusive"));
    assert.ok(report.properties.every((p) => /0\/3/.test(p.detail)));
  });

  it("preserves genuine violations even when other properties are unexercised or UI is empty", () => {
    const mountedNoPayment = makeSnaps({
      bodyText: "Total: $NaN",
      isAppMounted: true,
      hasViteErrorOverlay: false,
      hasPaymentInput: false,
      paymentPanelText: "",
    });
    const jsonl = [
      traceLine(0, null, [], mountedNoPayment),
      traceLine(
        1,
        { Click: { fingerprint: { tag: "button", text_content: "Break" } } },
        [{ name: "noNanOrInfinityTotals", violation: { Always: { condition: "!NAN" } } }],
        mountedNoPayment,
      ),
    ].join("\n");
    const report = buildPropertiesReport({
      profile: "openmouth",
      exitCode: 2,
      traceJsonl: jsonl,
      declaredProperties: omDeclared,
      hasTraceFile: true,
    });
    assert.equal(report.status, "violated");
    assert.equal(report.properties.find((p) => p.name === "noNanOrInfinityTotals")?.status, "violated");
    assert.equal(report.properties.find((p) => p.name === "paymentTotalsFinite")?.status, "inconclusive");
    assert.equal(report.properties.find((p) => p.name === "noReactCrashPage")?.status, "passed");

    const emptyOverlay = makeSnaps({ bodyText: "", hasRendered: false, hasViteErrorOverlay: true });
    const crashJsonl = [
      traceLine(0, null, [{ name: "noReactCrashPage", violation: { Always: { condition: "!overlay" } } }], emptyOverlay),
    ].join("\n");
    const crashReport = buildPropertiesReport({
      profile: "generic",
      exitCode: 2,
      traceJsonl: crashJsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(crashReport.status, "violated");
    assert.equal(crashReport.properties.find((p) => p.name === "noReactCrashPage")?.status, "violated");
    assert.equal(crashReport.properties.find((p) => p.name === "noNanOrInfinityTotals")?.status, "inconclusive");
  });

  it("refuses passed on malformed or truncated trace while retaining violations and trace file", () => {
    const snaps = makeSnaps({ bodyText: "Clinic", isAppMounted: true });
    const malformed = [traceLine(0, null, [], snaps), traceLine(1, "Wait", [], snaps), "{broken-json"].join("\n");
    const malformedReport = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: malformed,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(malformedReport.status, "inconclusive");
    assert.equal(malformedReport.trace, "trace.bombadil");
    assert.ok(malformedReport.properties.every((p) => p.status === "inconclusive"));
    assert.ok(malformedReport.notes.some((n) => n.includes("malformed trace JSON")));

    const violatedMalformed = [
      traceLine(0, null, [], snaps),
      traceLine(1, "Wait", [{ name: "noUncaughtExceptions", violation: { Always: { condition: "clean" } } }], snaps),
      "{broken-json",
    ].join("\n");
    const violReport = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: violatedMalformed,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(violReport.status, "violated");
    assert.equal(violReport.trace, "trace.bombadil");
    assert.equal(violReport.properties.find((p) => p.name === "noUncaughtExceptions")?.status, "violated");
    assert.equal(violReport.properties.find((p) => p.name === "appRendersContent")?.status, "inconclusive");

    const truncReport = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: [traceLine(0, null, [], snaps), traceLine(1, "Wait", [], snaps)].join("\n"),
      traceTruncated: true,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(truncReport.status, "inconclusive");
    assert.equal(truncReport.trace, "trace.bombadil");
    assert.ok(truncReport.properties.every((p) => p.status === "inconclusive"));
  });

  it("accepts valid non-state terminal metadata without rejecting the trace", () => {
    const snaps = makeSnaps({ bodyText: "Clinic", isAppMounted: true });
    const terminalMeta = JSON.stringify({
      action: { TypeText: { text: "325", delay_millis: null } },
      action_template_key: "3698092e77b6f678",
      error: { kind: "time_limit" },
    });
    const jsonl = [traceLine(0, null, [], snaps), traceLine(1, "Wait", [], snaps), terminalMeta].join("\n");
    assert.equal(parseTraceJsonl(jsonl).parseErrors, 0);
    const report = buildPropertiesReport({
      profile: "generic",
      exitCode: 0,
      traceJsonl: jsonl,
      declaredProperties: declared,
      hasTraceFile: true,
    });
    assert.equal(report.status, "passed");
    assert.equal(report.trace, "trace.bombadil");
  });

  it("detects stdout truncation precisely on chunk crossing in execAsync", async () => {
    const exact = await execAsync(process.execPath, ["-e", "process.stdout.write('a'.repeat(16))"], process.env, 16);
    assert.equal(exact.status, 0);
    assert.equal(exact.stdout.length, 16);
    assert.equal(exact.stdoutTruncated, false);

    const singleChunkCross = await execAsync(
      process.execPath,
      ["-e", "process.stdout.write('a'.repeat(20))"],
      process.env,
      16,
    );
    assert.equal(singleChunkCross.status, 0);
    assert.equal(singleChunkCross.stdout.length, 16);
    assert.equal(singleChunkCross.stdoutTruncated, true);
  });

  function writeNodeDecoder(dir, name, scriptLines) {
    const binPath = path.join(dir, name);
    fs.writeFileSync(binPath, ["#" + "!" + process.execPath, ...scriptLines].join("\n"), { mode: 0o755 });
    return binPath;
  }

  it("streams trace over 32MiB without dropping a late violation", async () => {
    const dir = tempDir("bombadil-stream-");
    const tracePath = path.join(dir, "trace.bombadil");
    fs.writeFileSync(tracePath, Buffer.from("BINARY-TRACE"));
    const okLine = traceLine(1, "Wait", [], makeSnaps({ bodyText: "x".repeat(64 * 1024) })) + "\n";
    const late = traceLine(541, "Wait", [{ name: "noNanOrInfinityTotals", violation: { Always: { condition: "!NaN" } } }], makeSnaps({ bodyText: "NaN" })) + "\n";
    const bin = writeNodeDecoder(dir, "decoder-bin", [
      "const ok = " + JSON.stringify(okLine) + ";",
      "for (let i = 0; i < 540; i += 1) process.stdout.write(ok);",
      "process.stdout.write(" + JSON.stringify(late) + ");",
    ]);
    const notes = [];
    const streamed = await readTraceFromSandbox(bin, tracePath, process.env, notes);
    assert.equal(streamed.traceIncomplete, false);
    assert.equal(streamed.parsedTrace.parseErrors, 0);
    const report = buildPropertiesReport({
      profile: "generic", exitCode: 0, parsedTrace: streamed.parsedTrace,
      traceIncomplete: streamed.traceIncomplete, declaredProperties: declared,
      hasTraceFile: streamed.hasTraceFile, extraNotes: notes,
    });
    assert.equal(report.status, "violated");
    assert.equal(report.trace, "trace.bombadil");
    assert.equal(report.properties.find((p) => p.name === "noNanOrInfinityTotals")?.status, "violated");
  });

  it("fails closed when trace decoder exits non-zero after partial output", async () => {
    const dir = tempDir("bombadil-fail-");
    const tracePath = path.join(dir, "trace.bombadil");
    fs.writeFileSync(tracePath, Buffer.from("BINARY-TRACE"));
    const okSnaps = makeSnaps({ bodyText: "Clinic", isAppMounted: true });
    const partial = [traceLine(0, null, [], okSnaps), traceLine(1, "Wait", [], okSnaps)].join("\n") + "\n";
    const bin = writeNodeDecoder(dir, "decoder-fail", [
      "process.stdout.write(" + JSON.stringify(partial) + ");",
      'process.stderr.write("corrupt record");',
      "process.exitCode = 1;",
    ]);
    const notes = [];
    const decoded = await readTraceFromSandbox(bin, tracePath, process.env, notes);
    assert.equal(decoded.traceIncomplete, true);
    const report = buildPropertiesReport({
      profile: "generic", exitCode: 0, parsedTrace: decoded.parsedTrace,
      traceIncomplete: decoded.traceIncomplete, declaredProperties: declared,
      hasTraceFile: decoded.hasTraceFile, extraNotes: notes,
    });
    assert.equal(report.status, "inconclusive");
    assert.equal(report.trace, "trace.bombadil");
    assert.ok(report.properties.every((p) => p.status === "inconclusive"));
  });
});

describe("finalizePropertiesReport", () => {
  it("copies a verified regular trace file and rejects symlinked traces", () => {
    const scratchOut = tempDir("prop-scratch-");
    const finalOut = tempDir("prop-final-");
    const traceBytes = Buffer.from("BOMBADIL-TRACE-PAYLOAD");
    fs.writeFileSync(path.join(scratchOut, "trace.bombadil"), traceBytes);

    const raw = {
      version: 1,
      engine: "bombadil",
      profile: "openmouth",
      scope: "working-copy",
      status: "passed",
      actions: 5,
      properties: [{ name: "noNanOrInfinityTotals", status: "passed", detail: "observed 5 actions" }],
      trace: "trace.bombadil",
      notes: [],
    };
    const out = finalizePropertiesReport(raw, { scratchOut, finalOut, profile: "openmouth" });
    assert.equal(out.trace, "trace.bombadil");
    assert.deepEqual(fs.readFileSync(path.join(finalOut, "trace.bombadil")), traceBytes);

    const symScratch = tempDir("prop-sym-scratch-");
    const symFinal = tempDir("prop-sym-final-");
    fs.symlinkSync("/etc/hosts", path.join(symScratch, "trace.bombadil"));
    const badOut = finalizePropertiesReport(raw, { scratchOut: symScratch, finalOut: symFinal, profile: "openmouth" });
    assert.equal(badOut.trace, null);
    assert.equal(badOut.status, "inconclusive");
    assert.ok(!fs.existsSync(path.join(symFinal, "trace.bombadil")));
  });
});

describe("createApiMockMiddleware", () => {
  async function invokeMiddleware(middleware, { method = "GET", url = "/api/auth/me", body = null }) {
    const chunks = body ? [Buffer.from(JSON.stringify(body))] : [];
    const req = Readable.from(chunks);
    req.method = method;
    req.url = url;
    req.headers = body ? { "content-type": "application/json" } : {};

    let statusCode = 0;
    let headers = {};
    let responseBody = "";
    let passedToNext = false;

    const res = {
      writeHead(code, hdrs = {}) {
        statusCode = code;
        headers = hdrs;
      },
      end(data = "") {
        responseBody = Buffer.isBuffer(data) ? data.toString("utf8") : String(data);
      },
    };

    await new Promise((resolve) => {
      res.end = (data = "") => {
        responseBody = Buffer.isBuffer(data) ? data.toString("utf8") : String(data);
        resolve();
      };
      middleware(req, res, () => {
        passedToNext = true;
        resolve();
      });
    });

    return { statusCode, headers, body: responseBody ? JSON.parse(responseBody) : null, passedToNext };
  }

  it("intercepts /api requests via createOpenmouth and lets non-API assets fall through", async () => {
    const middleware = createApiMockMiddleware("openmouth");
    const me = await invokeMiddleware(middleware, { method: "GET", url: "/api/me" });
    assert.equal(me.passedToNext, false);
    assert.equal(me.statusCode, 200);
    assert.ok(me.body && me.body.data && typeof me.body.data.email === "string");
    assert.ok(me.body.data.email.includes("example"));

    const asset = await invokeMiddleware(middleware, { method: "GET", url: "/src/main.tsx" });
    assert.equal(asset.passedToNext, true);
  });

  it("parses JSON POST bodies for openmouth mutations without touching external services", async () => {
    const middleware = createApiMockMiddleware("openmouth");
    const created = await invokeMiddleware(middleware, {
      method: "POST",
      url: "/api/visits",
      body: { patient_id: "00000000-0000-4000-8003-000000000001", chief_complaint: "Checkup" },
    });
    assert.equal(created.passedToNext, false);
    assert.ok(created.statusCode === 200 || created.statusCode === 201);
    assert.ok(created.body && created.body.data && typeof created.body.data.id === "string");
  });
});
