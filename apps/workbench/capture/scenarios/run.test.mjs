import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import { buildBwrapArgv, finalizeReport, parseArgs, resolveToolsNodeModules, run, snapshotSource } from "./run.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const scratchDirs = [];

function tempDir(prefix) {
  const dir = fs.mkdtempSync(path.join(process.env.ULTRON_TMPDIR || os.tmpdir(), prefix));
  scratchDirs.push(dir);
  return dir;
}

function write(root, rel, content) {
  const file = path.join(root, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
}

after(() => {
  for (const dir of scratchDirs) fs.rmSync(dir, { recursive: true, force: true });
});

const PNG = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.alloc(16)]);

function fixtureRepo() {
  const repo = tempDir("cov-repo-");
  write(repo, "index.html", '<div id="root"></div><script type="module" src="/src/main.js"></script>');
  write(repo, "package.json", '{"type":"module"}');
  write(repo, "vite.config.js", "export default {};");
  write(repo, "src/main.js", "document.body.textContent = 'hi';");
  write(repo, "src/app.css", "body{}");
  write(repo, "src/app.test.js", "test");
  write(repo, "src/.hidden.js", "x");
  write(repo, "src/api-secret.js", "x");
  write(repo, "src/key.pem", "x");
  write(repo, "src/data.csv", "x");
  write(repo, "src/big.json", "x".repeat(9 * 1024 * 1024));
  write(repo, ".env", "SECRET=host-secret");
  write(repo, ".env.local", "SECRET=host-secret");
  write(repo, "node_modules/pkg/index.js", "x");
  write(repo, "server/db.js", "x");
  fs.symlinkSync("/etc/passwd", path.join(repo, "src/passwd.js"));
  fs.symlinkSync("/etc", path.join(repo, "src/etc"));
  return repo;
}

describe("parseArgs", () => {
  const ok = ["--repo", "/a", "--out", "/b", "--profile", "openmouth"];
  it("accepts the documented invocation", () => {
    assert.deepEqual(parseArgs(ok), { repo: "/a", out: "/b", profile: "openmouth", timeoutMs: 360000 });
    assert.deepEqual(
      parseArgs([...ok, "--timeout-ms", "45000", "--max-routes", "12", "--tools-dir", "/opt/tools"]),
      { repo: "/a", out: "/b", profile: "openmouth", timeoutMs: 45000, maxRoutes: 12, toolsDir: "/opt/tools" },
    );
    assert.deepEqual(
      parseArgs([...ok, "--properties"]),
      { repo: "/a", out: "/b", profile: "openmouth", timeoutMs: 120000, properties: true },
    );
    assert.deepEqual(
      parseArgs(["--properties", ...ok, "--timeout-ms", "300000", "--time-limit-sec", "25"]),
      { repo: "/a", out: "/b", profile: "openmouth", timeoutMs: 120000, properties: true, timeLimitSec: 25 },
    );
  });
  it("rejects relative paths, unknown profiles and stray flags", () => {
    assert.throws(() => parseArgs(["--repo", "a", "--out", "/b", "--profile", "generic"]), /absolute/);
    assert.throws(() => parseArgs(["--repo", "/a", "--out", "/b", "--profile", "../x"]), /unknown profile/);
    assert.throws(() => parseArgs([...ok, "--shell", "x"]), /bad argument/);
    assert.throws(() => parseArgs(["--repo", "/a", "--out", "/b"]), /missing --profile/);
  });
});

describe("snapshotSource", () => {
  const snapshotOf = (repo) => {
    const dest = tempDir("cov-snap-");
    return { dest, ...snapshotSource(repo, dest) };
  };
  const listing = (dir) => {
    const found = [];
    const walk = (rel) => {
      for (const e of fs.readdirSync(path.join(dir, rel), { withFileTypes: true })) {
        const child = path.join(rel, e.name);
        if (e.isDirectory()) walk(child);
        else found.push(child);
      }
    };
    walk("");
    return found.sort();
  };

  it("copies only allowlisted regular UI sources", () => {
    const { dest, fileCount, skipped } = snapshotOf(fixtureRepo());
    assert.deepEqual(listing(dest), ["index.html", "package.json", "src/app.css", "src/main.js", "vite.config.js"]);
    assert.equal(fileCount, 5);
    assert.ok(skipped.private >= 4, "dotfiles, secrets and node_modules must be counted as skipped");
    assert.equal(skipped.oversize, 1);
  });

  it("fingerprints content, not timestamps", () => {
    const repo = fixtureRepo();
    const a = snapshotOf(repo).fingerprint;
    assert.equal(snapshotOf(repo).fingerprint, a, "same sources must give the same fingerprint");
    write(repo, "src/main.js", "document.body.textContent = 'changed';");
    assert.notEqual(snapshotOf(repo).fingerprint, a, "edited sources must change the fingerprint");
  });

  it("refuses a repo without an entry html", () => {
    const repo = tempDir("cov-empty-");
    write(repo, "src/main.js", "x");
    assert.throws(() => snapshotOf(repo), /index\.html/);
  });
});

describe("buildBwrapArgv", () => {
  const argv = buildBwrapArgv({
    nodeBin: "/n/node", trustedDir: "/t", toolsNodeModules: "/tools/nm", targetNodeModules: "/r/nm",
    browsers: [["/b/chromium-1", "/browsers/chromium-2"]], scratch: "/s", innerArgs: ["--profile", "generic"],
  });
  it("isolates network and environment and dies with the parent", () => {
    for (const flag of ["--unshare-net", "--clearenv", "--die-with-parent", "--unshare-all", "--new-session"]) {
      assert.ok(argv.includes(flag), `${flag} missing`);
    }
  });
  it("mounts bombadil binary read-only when supplied", () => {
    const argv = buildBwrapArgv({
      nodeBin: "/usr/bin/node",
      trustedDir: "/trusted",
      toolsNodeModules: null,
      targetNodeModules: "/repo/node_modules",
      bombadilBin: "/opt/bombadil-tools/bombadil",
      scratch: tempDir("bwrap-bombadil-"),
      innerArgs: ["--properties", "--profile", "openmouth"],
    });
    const idx = argv.indexOf("/opt/bombadil-tools/bombadil");
    assert.ok(idx > 0, "bombadil binary must be mounted");
    assert.equal(argv[idx - 1], "--ro-bind");
    assert.equal(argv[idx + 1], "/runtime/bin/bombadil");
  });

  it("makes only scratch app, tmp and out writable and never mounts home", () => {
    const writable = [];
    argv.forEach((a, i) => {
      if (a === "--bind") writable.push(argv[i + 1]);
    });
    assert.deepEqual(writable, ["/s/tmp", "/s/app", "/s/out"]);
    assert.ok(!argv.some((a) => a.startsWith(os.homedir())), "no host home path may reach bwrap");
  });
});

describe("finalizeReport", () => {
  const snapshot = { fileCount: 1, totalBytes: 1, skipped: {} };
  const ctx = () => {
    const scratchOut = tempDir("cov-sout-");
    const finalOut = tempDir("cov-fout-");
    return { scratchOut, finalOut, profile: "generic", fingerprint: "sha256:x", snapshot, extraGaps: [] };
  };
  const raw = (states) => ({ startedAt: "t", routes: [{ path: "/", source: "src/a.tsx", status: "captured", reason: "", states }], gaps: [] });

  it("copies valid PNGs and keeps the contract shape", () => {
    const c = ctx();
    fs.writeFileSync(path.join(c.scratchOut, "home.png"), PNG);
    const report = finalizeReport(raw([{ name: "default", image: "home.png" }]), c);
    assert.equal(report.version, 1);
    assert.equal(report.engine, "flashwright");
    assert.equal(report.scope, "working-copy");
    assert.equal(report.routes[0].status, "captured");
    assert.ok(fs.existsSync(path.join(c.finalOut, "home.png")));
  });

  it("demotes routes whose screenshots are traversal, symlink or not PNG", () => {
    const c = ctx();
    fs.writeFileSync(path.join(c.scratchOut, "fake.png"), "not a png at all");
    fs.symlinkSync("/etc/passwd", path.join(c.scratchOut, "link.png"));
    for (const image of ["../x.png", "/etc/passwd", "fake.png", "link.png", "missing.png", "a/b.png"]) {
      const report = finalizeReport(raw([{ name: "s", image }]), c);
      assert.equal(report.routes[0].status, "failed", `${image} must demote the route`);
      assert.deepEqual(report.routes[0].states, []);
    }
    assert.deepEqual(fs.readdirSync(c.finalOut), []);
  });

  it("preserves valid diagnostic PNG screenshots on failed routes", () => {
    const c = ctx();
    fs.writeFileSync(path.join(c.scratchOut, "err.png"), PNG);
    const report = finalizeReport(
      {
        startedAt: "t",
        routes: [{
          path: "/sign/synthetic-token",
          source: "src/router.tsx:16",
          status: "failed",
          reason: "unavailable screen: Consent link unavailable",
          states: [{ name: "unavailable", image: "err.png" }],
        }],
        gaps: ["route /sign/synthetic-token rendered unavailable/error screen"],
      },
      c,
    );
    assert.equal(report.routes[0].status, "failed");
    assert.deepEqual(report.routes[0].states, [{ name: "unavailable", image: "err.png" }]);
    assert.ok(fs.existsSync(path.join(c.finalOut, "err.png")));
  });

  it("rejects a malformed report", () => {
    assert.throws(() => finalizeReport({ routes: "x" }, ctx()), /malformed/);
  });
});

describe("resolveToolsNodeModules", () => {
  it("requires an explicit or configured tools dir with no hardcoded fallback", () => {
    const emptyDir = tempDir("cov-notools-");
    const prevDir = process.env.ULTRON_UI_TOOLS_DIR;
    const prevNm = process.env.ULTRON_UI_TOOLS_NODE_MODULES;
    delete process.env.ULTRON_UI_TOOLS_DIR;
    delete process.env.ULTRON_UI_TOOLS_NODE_MODULES;
    try {
      assert.throws(() => resolveToolsNodeModules({ trustedDir: emptyDir }), /ULTRON_UI_TOOLS_DIR/);
    } finally {
      if (prevDir !== undefined) process.env.ULTRON_UI_TOOLS_DIR = prevDir;
      if (prevNm !== undefined) process.env.ULTRON_UI_TOOLS_NODE_MODULES = prevNm;
    }
  });

  it("resolves flashwright from ULTRON_UI_TOOLS_DIR", () => {
    const fakeTools = tempDir("cov-tools-");
    fs.mkdirSync(path.join(fakeTools, "node_modules", "flashwright"), { recursive: true });
    const emptyTrusted = tempDir("cov-trusted-empty-");
    const prevDir = process.env.ULTRON_UI_TOOLS_DIR;
    const prevNm = process.env.ULTRON_UI_TOOLS_NODE_MODULES;
    delete process.env.ULTRON_UI_TOOLS_NODE_MODULES;
    process.env.ULTRON_UI_TOOLS_DIR = fakeTools;
    try {
      assert.equal(
        resolveToolsNodeModules({ trustedDir: emptyTrusted }),
        fs.realpathSync(path.join(fakeTools, "node_modules")),
      );
    } finally {
      if (prevDir !== undefined) process.env.ULTRON_UI_TOOLS_DIR = prevDir;
      else delete process.env.ULTRON_UI_TOOLS_DIR;
      if (prevNm !== undefined) process.env.ULTRON_UI_TOOLS_NODE_MODULES = prevNm;
    }
  });
});

function configuredToolsNodeModules() {
  if (process.env.ULTRON_UI_TOOLS_NODE_MODULES) return process.env.ULTRON_UI_TOOLS_NODE_MODULES;
  if (process.env.ULTRON_UI_TOOLS_DIR) return path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules");
  return undefined;
}

const toolsNodeModules = configuredToolsNodeModules();
const targetNodeModules = process.env.ULTRON_UI_TARGET_NODE_MODULES;
const bwrapOk = spawnSync("bwrap", ["--version"]).status === 0;
const smokeSkip = !bwrapOk || !toolsNodeModules || !targetNodeModules
  ? "set ULTRON_UI_TOOLS_DIR (or ULTRON_UI_TOOLS_NODE_MODULES) and ULTRON_UI_TARGET_NODE_MODULES and install bwrap"
  : false;

const MOCK_EXPLORE = `
import { chromium } from "flashwright";
import fs from "node:fs";
export async function explore({ baseUrl, out, profile }) {
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage();
    await page.goto(baseUrl);
    await page.waitForFunction(() => document.body.dataset.probe);
    const probe = await page.evaluate(() => document.body.dataset.probe);
    await page.screenshot({ path: out + "/home.png" });
    return { version: 1, profile, routes: [{ path: "/", source: "src/main.js", status: "captured", reason: probe, states: [{ name: "default", image: "home.png" }] }], gaps: [] };
  } finally {
    await browser.close();
  }
}
`;

describe("sandboxed smoke (real bwrap, Vite and Chromium)", { skip: smokeSkip }, () => {
  it("renders the fixture with no network, env, home or host-file access", { timeout: 120000 }, async () => {
    const repo = tempDir("cov-smoke-");
    const home = os.homedir();
    write(repo, "index.html", '<script type="module" src="/src/main.js"></script>');
    write(repo, "package.json", '{"type":"module"}');
    write(repo, ".env", "VITE_APP_ENV=host-secret");
    write(repo, "vite.config.js", `
      import fs from "node:fs";
      const net = await fetch("http://1.1.1.1/", { signal: AbortSignal.timeout(1500) }).then(() => "reachable", () => "blocked");
      let hostWrite = "WRITTEN";
      try {
        fs.writeFileSync(${JSON.stringify(path.join(home, ".ui-coverage-probe"))}, "x");
      } catch (err) {
        hostWrite = err && err.code ? "blocked:" + err.code : "blocked";
      }
      const probe = JSON.stringify({
        net,
        hostWrite,
        home: fs.existsSync(${JSON.stringify(home)}) ? "visible" : "hidden",
        leakedEnv: Object.keys(process.env).filter((k) => /SECRET|TOKEN|KEY/.test(k)),
        envFile: fs.existsSync(${JSON.stringify(path.join(repo, ".env"))}) ? "host" : "synthetic",
      });
      export default { define: { __PROBE__: JSON.stringify(probe) } };
    `);
    write(repo, "src/main.js", "document.body.dataset.probe = __PROBE__ + '|' + import.meta.env.VITE_APP_ENV;");

    const trusted = tempDir("cov-trusted-");
    fs.copyFileSync(path.join(HERE, "run.mjs"), path.join(trusted, "run.mjs"));
    fs.writeFileSync(path.join(trusted, "explore.mjs"), MOCK_EXPLORE);
    const out = path.join(tempDir("cov-out-"), "run");

    process.env.ULTRON_SMOKE_SECRET_TOKEN = "must-not-leak";
    const report = await run({
      repo, out, profile: "generic", trustedDir: trusted,
      nodeModules: targetNodeModules, toolsNodeModules, timeoutMs: 100000,
    });
    delete process.env.ULTRON_SMOKE_SECRET_TOKEN;

    const [route] = report.routes;
    assert.equal(route.status, "captured", route.reason);
    const [probe, env] = route.reason.split("|");
    const facts = JSON.parse(probe);
    assert.equal(facts.net, "blocked", "network must be unreachable");
    assert.match(facts.hostWrite, /^blocked/, "target code must not write to the host");
    assert.equal(facts.home, "hidden", "home must not be mounted");
    assert.deepEqual(facts.leakedEnv, [], "host environment must not reach the sandbox");
    assert.equal(facts.envFile, "synthetic");
    assert.equal(env, "coverage", "the synthetic .env must be used, not the host one");
    assert.ok(!fs.existsSync(path.join(home, ".ui-coverage-probe")));
    assert.ok(fs.readFileSync(path.join(out, "home.png")).subarray(1, 4).toString() === "PNG");
    const saved = JSON.parse(fs.readFileSync(path.join(out, "report.json"), "utf8"));
    assert.ok(saved.fingerprint.startsWith("sha256:"));
    assert.equal(saved.sourceFingerprint, saved.fingerprint);
  });

  it("kills the sandbox on timeout and leaves no report", { timeout: 60000 }, async () => {
    const repo = tempDir("cov-hang-");
    write(repo, "index.html", '<script type="module" src="/src/main.js"></script>');
    write(repo, "package.json", '{"type":"module"}');
    write(repo, "vite.config.js", "export default {};");
    write(repo, "src/main.js", "x");
    const trusted = tempDir("cov-trusted-");
    fs.copyFileSync(path.join(HERE, "run.mjs"), path.join(trusted, "run.mjs"));
    fs.writeFileSync(path.join(trusted, "explore.mjs"), "export async function explore() { await new Promise(() => {}); }");
    const out = path.join(tempDir("cov-out-"), "run");
    await assert.rejects(
      run({ repo, out, profile: "generic", trustedDir: trusted, nodeModules: targetNodeModules, toolsNodeModules, timeoutMs: 8000 }),
      /timed out/,
    );
    assert.ok(!fs.existsSync(path.join(out, "report.json")));
    const left = spawnSync("pgrep", ["-f", "ui-coverage-"]).stdout.toString().trim();
    assert.equal(left, "", "no sandbox process may outlive the timeout");
  });
});
