import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

let bombadilModulePromise;
function loadBombadil() {
  bombadilModulePromise ??= import("./bombadil.mjs");
  return bombadilModulePromise;
}

const HERE = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_TIMEOUT_MS = 360_000;
const DEFAULT_PROPERTIES_TIMEOUT_MS = 120_000;
const MAX_PROPERTIES_TIMEOUT_MS = 120_000;
const DEFAULT_PROPERTIES_TIME_LIMIT_SEC = 30;
const MAX_FILE_BYTES = 8 * 1024 * 1024;
const ALLOWED_PROFILES = new Set(["openmouth", "generic"]);
const VALID_STATUSES = new Set(["captured", "redirected", "failed", "skipped"]);
const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const SAFE_IMAGE_RE = /^[A-Za-z0-9._-]+\.png$/;

const ROOT_EXACT_FILES = new Set(["index.html", "package.json", "components.json", "tsconfig.json"]);
const ROOT_CONFIG_RE = /^(?:(?:vite|postcss|tailwind)\.config\.[cm]?[jt]s|tsconfig\.[A-Za-z0-9_-]+\.json)$/;
const ROOT_UI_DIRS = new Set([
  "src", "components", "lib", "hooks", "public", "styles", "assets", "app", "pages", "routes", "shared", "types", "utils",
]);
const UI_EXTENSIONS = new Set([
  ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts",
  ".css", ".scss", ".sass", ".less", ".json", ".html",
  ".svg", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico",
  ".woff", ".woff2", ".ttf", ".eot", ".otf", ".glsl", ".vert", ".frag",
]);
const SECRET_EXT_RE = /\.(?:pem|key|p12|pfx|crt|cer|der|jks|keystore|kdbx|env)$/i;
const SECRET_NAME_RE = /(?:^|[._-])(?:secret|secrets|credential|credentials|password|passwd|private|apikey|api[_-]?key|token)(?:[._-]|$)/i;
const TEST_FILE_RE = /\.(?:test|spec)\.[cm]?[jt]sx?$/i;

const SYSTEM_RO_BINDS = [
  "/lib", "/lib64", "/bin", "/sbin",
  "/etc/ld.so.cache", "/etc/ld.so.conf", "/etc/ld.so.conf.d",
  "/etc/fonts", "/etc/ssl", "/etc/ca-certificates", "/etc/alternatives",
  "/etc/hosts", "/etc/nsswitch.conf", "/etc/localtime",
];

function parsePositiveInt(raw, flag) {
  const num = Number(raw);
  if (!Number.isInteger(num) || num <= 0) {
    throw new Error(`bad argument: ${flag} must be a positive integer`);
  }
  return num;
}

function requireAbsolute(raw, flag) {
  if (!raw || !path.isAbsolute(raw)) {
    throw new Error(`${flag} must be an absolute path`);
  }
  return raw;
}

function parseProfile(value) {
  if (!ALLOWED_PROFILES.has(value)) throw new Error(`unknown profile: ${value}`);
  return value;
}

const VALUE_FLAG_PARSERS = {
  "--repo": (value) => ["repo", requireAbsolute(value, "--repo")],
  "--out": (value) => ["out", requireAbsolute(value, "--out")],
  "--profile": (value) => ["profile", parseProfile(value)],
  "--timeout-ms": (value) => ["timeoutMs", parsePositiveInt(value, "--timeout-ms")],
  "--max-routes": (value) => ["maxRoutes", parsePositiveInt(value, "--max-routes")],
  "--tools-dir": (value) => ["toolsDir", requireAbsolute(value, "--tools-dir")],
  "--bombadil-bin": (value) => ["bombadilBin", requireAbsolute(value, "--bombadil-bin")],
  "--time-limit-sec": (value) => ["timeLimitSec", parsePositiveInt(value, "--time-limit-sec")],
};

export function parseArgs(argv) {
  const state = { properties: false };
  for (let i = 0; i < argv.length; ) {
    const flag = argv[i];
    if (flag === "--properties") {
      state.properties = true;
      i += 1;
      continue;
    }
    const parser = Object.hasOwn(VALUE_FLAG_PARSERS, flag) ? VALUE_FLAG_PARSERS[flag] : null;
    if (!parser || argv[i + 1] === undefined) throw new Error(`bad argument: ${flag}`);
    const [key, parsed] = parser(argv[i + 1]);
    state[key] = parsed;
    i += 2;
  }

  if (!state.repo) throw new Error("missing --repo");
  if (!state.out) throw new Error("missing --out");
  if (!state.profile) throw new Error("missing --profile");

  const defaultTimeout = state.properties ? DEFAULT_PROPERTIES_TIMEOUT_MS : DEFAULT_TIMEOUT_MS;
  const rawTimeout = state.timeoutMs ?? defaultTimeout;
  const timeoutMs = state.properties ? Math.min(rawTimeout, MAX_PROPERTIES_TIMEOUT_MS) : rawTimeout;
  const result = { repo: state.repo, out: state.out, profile: state.profile, timeoutMs };
  if (state.properties) result.properties = true;
  for (const key of ["maxRoutes", "toolsDir", "bombadilBin", "timeLimitSec"]) {
    if (state[key] !== undefined) result[key] = state[key];
  }
  return result;
}

function isPrivateEntry(name) {
  return name.startsWith(".") || name === "node_modules" || SECRET_EXT_RE.test(name) || SECRET_NAME_RE.test(name);
}

function isTestEntry(name) {
  return name === "__tests__" || name === "__mocks__" || TEST_FILE_RE.test(name);
}

function isAllowedRootFile(name) {
  return ROOT_EXACT_FILES.has(name) || ROOT_CONFIG_RE.test(name);
}

function copySnapshotFile(srcPath, destPath, rel, state) {
  const stat = fs.lstatSync(srcPath);
  if (!stat.isFile()) {
    state.skipped.other += 1;
    return;
  }
  if (stat.size > MAX_FILE_BYTES) {
    state.skipped.oversize += 1;
    return;
  }
  const bytes = fs.readFileSync(srcPath);
  fs.mkdirSync(path.dirname(destPath), { recursive: true });
  fs.writeFileSync(destPath, bytes);
  state.hash.update(rel);
  state.hash.update("\0");
  state.hash.update(bytes);
  state.hash.update("\0");
  state.fileCount += 1;
  state.totalBytes += bytes.length;
  state.copied.add(rel);
}

function walkUiDir(repo, dest, relDir, state) {
  const fullDir = path.join(repo, relDir);
  const entries = fs.readdirSync(fullDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    const name = entry.name;
    const rel = `${relDir}/${name}`;
    if (entry.isSymbolicLink()) {
      state.skipped.symlink += 1;
      continue;
    }
    if (isPrivateEntry(name)) {
      state.skipped.private += 1;
      continue;
    }
    if (isTestEntry(name)) {
      state.skipped.test += 1;
      continue;
    }
    if (entry.isDirectory()) {
      walkUiDir(repo, dest, rel, state);
      continue;
    }
    if (!UI_EXTENSIONS.has(path.extname(name).toLowerCase())) {
      state.skipped.other += 1;
      continue;
    }
    copySnapshotFile(path.join(fullDir, name), path.join(dest, rel), rel, state);
  }
}

export function snapshotSource(repo, dest) {
  fs.mkdirSync(dest, { recursive: true });
  const state = {
    hash: crypto.createHash("sha256"),
    fileCount: 0,
    totalBytes: 0,
    copied: new Set(),
    skipped: { private: 0, symlink: 0, oversize: 0, test: 0, other: 0 },
  };

  const rootEntries = fs.readdirSync(repo, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of rootEntries) {
    const name = entry.name;
    if (entry.isSymbolicLink()) {
      state.skipped.symlink += 1;
      continue;
    }
    if (isPrivateEntry(name)) {
      state.skipped.private += 1;
      continue;
    }
    if (entry.isDirectory()) {
      if (ROOT_UI_DIRS.has(name)) walkUiDir(repo, dest, name, state);
      else state.skipped.other += 1;
      continue;
    }
    if (isAllowedRootFile(name)) {
      copySnapshotFile(path.join(repo, name), path.join(dest, name), name, state);
    } else {
      state.skipped.other += 1;
    }
  }

  if (!state.copied.has("index.html")) {
    throw new Error("target repo must contain a regular index.html at root");
  }

  return {
    fingerprint: `sha256:${state.hash.digest("hex")}`,
    fileCount: state.fileCount,
    totalBytes: state.totalBytes,
    skipped: state.skipped,
  };
}

export function buildBwrapArgv(opts) {
  const argv = [
    "--unshare-all",
    "--unshare-net",
    "--clearenv",
    "--die-with-parent",
    "--new-session",
    "--proc", "/proc",
    "--dev", "/dev",
    "--tmpfs", "/dev/shm",
    "--tmpfs", "/run",
    "--ro-bind", "/usr", "/usr",
  ];

  for (const sysPath of SYSTEM_RO_BINDS) {
    argv.push("--ro-bind-try", sysPath, sysPath);
  }

  argv.push(
    "--bind", path.join(opts.scratch, "tmp"), "/tmp",
    "--bind", path.join(opts.scratch, "app"), "/app",
    "--bind", path.join(opts.scratch, "out"), "/out",
    "--ro-bind", opts.targetNodeModules, "/deps/node_modules",
    "--ro-bind", opts.trustedDir, "/trusted/src",
    "--ro-bind", opts.nodeBin, "/runtime/bin/node",
  );
  if (opts.toolsNodeModules) {
    argv.push("--ro-bind", opts.toolsNodeModules, "/trusted/node_modules");
  }
  if (opts.bombadilBin) {
    argv.push("--ro-bind", opts.bombadilBin, "/runtime/bin/bombadil");
  }

  for (const [hostDir, containerDir] of opts.browsers ?? []) {
    argv.push("--ro-bind", hostDir, containerDir);
  }

  argv.push(
    "--setenv", "PATH", "/runtime/bin:/usr/local/bin:/usr/bin:/bin",
    "--setenv", "HOME", "/tmp/home",
    "--setenv", "TMPDIR", "/tmp",
    "--setenv", "XDG_CONFIG_HOME", "/tmp/xdg-config",
    "--setenv", "XDG_CACHE_HOME", "/tmp/xdg-cache",
    "--setenv", "PLAYWRIGHT_BROWSERS_PATH", "/browsers",
    "--setenv", "NODE_ENV", "development",
    "--setenv", "BROWSER", "none",
    "--setenv", "VITE_ALLOWED_HOSTS", "127.0.0.1,localhost",
    "--setenv", "CI", "1",
    "--chdir", "/app",
    "--",
    "/runtime/bin/node",
    "/trusted/src/run.mjs",
    "--inner",
    ...(opts.innerArgs ?? []),
  );

  return argv;
}

function readValidPng(scratchOut, imageName) {
  if (typeof imageName !== "string" || !SAFE_IMAGE_RE.test(imageName) || path.basename(imageName) !== imageName) {
    return null;
  }
  const srcPath = path.join(scratchOut, imageName);
  if (!fs.existsSync(srcPath)) return null;
  const stat = fs.lstatSync(srcPath);
  if (!stat.isFile() || stat.isSymbolicLink() || stat.size < PNG_MAGIC.length) return null;
  const bytes = fs.readFileSync(srcPath);
  if (!bytes.subarray(0, PNG_MAGIC.length).equals(PNG_MAGIC)) return null;
  return bytes;
}

function validateRoute(route, scratchOut, finalOut) {
  const pathVal = typeof route?.path === "string" ? route.path : "/";
  const sourceVal = typeof route?.source === "string" ? route.source : "unknown";
  const statusVal = VALID_STATUSES.has(route?.status) ? route.status : "failed";
  const reasonVal = typeof route?.reason === "string" ? route.reason : "";
  const rawStates = Array.isArray(route?.states) ? route.states : [];

  const pendingWrites = [];
  const validStates = [];
  for (const st of rawStates) {
    const name = typeof st?.name === "string" && st.name ? st.name : "default";
    const image = st?.image;
    const pngBytes = readValidPng(scratchOut, image);
    if (!pngBytes) {
      return {
        path: pathVal,
        source: sourceVal,
        status: "failed",
        reason: `invalid screenshot artifact rejected: ${String(image)}`,
        states: [],
      };
    }
    pendingWrites.push([image, pngBytes]);
    validStates.push({ name, image });
  }

  for (const [image, bytes] of pendingWrites) {
    fs.writeFileSync(path.join(finalOut, image), bytes);
  }

  return {
    path: pathVal,
    source: sourceVal,
    status: statusVal,
    reason: reasonVal,
    states: validStates,
  };
}

export function finalizeReport(rawReport, ctx) {
  if (!rawReport || typeof rawReport !== "object" || !Array.isArray(rawReport.routes)) {
    throw new Error("malformed coverage report: routes array is required");
  }
  fs.mkdirSync(ctx.finalOut, { recursive: true });
  const routes = rawReport.routes.map((r) => validateRoute(r, ctx.scratchOut, ctx.finalOut));
  const rawGaps = Array.isArray(rawReport.gaps) ? rawReport.gaps.filter((g) => typeof g === "string") : [];
  const extraGaps = Array.isArray(ctx.extraGaps) ? ctx.extraGaps : [];
  const gaps = [...new Set([...rawGaps, ...extraGaps])];

  return {
    version: 1,
    engine: "flashwright",
    profile: ctx.profile,
    scope: "working-copy",
    startedAt: typeof rawReport.startedAt === "string" ? rawReport.startedAt : new Date().toISOString(),
    sourceFingerprint: ctx.fingerprint,
    fingerprint: ctx.fingerprint,
    routes,
    gaps,
  };
}

export function resolveToolsNodeModules(opts = {}) {
  const candidates = [
    opts.toolsNodeModules,
    path.join(opts.trustedDir ?? HERE, "node_modules"),
    opts.toolsDir ? path.join(opts.toolsDir, "node_modules") : null,
    process.env.ULTRON_UI_TOOLS_NODE_MODULES,
    process.env.ULTRON_UI_TOOLS_DIR ? path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules") : null,
  ].filter(Boolean);

  for (const dir of candidates) {
    if (fs.existsSync(path.join(dir, "flashwright"))) {
      return fs.realpathSync(dir);
    }
  }
  throw new Error("unable to locate tools node_modules containing flashwright; pass --tools-dir or set ULTRON_UI_TOOLS_DIR");
}

function resolveTargetNodeModules(opts) {
  const candidates = [
    opts.nodeModules,
    path.join(opts.repo, "node_modules"),
    process.env.ULTRON_UI_TARGET_NODE_MODULES,
  ].filter(Boolean);

  for (const dir of candidates) {
    if (fs.existsSync(dir)) return fs.realpathSync(dir);
  }
  throw new Error("unable to locate target repo node_modules");
}

function resolveExpectedRevisions(toolsNodeModules) {
  const jsonPath = path.join(toolsNodeModules, "playwright-core", "browsers.json");
  if (!fs.existsSync(jsonPath)) return {};
  const parsed = JSON.parse(fs.readFileSync(jsonPath, "utf8"));
  const revisions = {};
  for (const entry of parsed.browsers ?? []) {
    if (entry.name && entry.revision) revisions[entry.name] = String(entry.revision);
  }
  return revisions;
}

function findPlaywrightBrowserDirs(toolsNodeModules) {
  const revisions = resolveExpectedRevisions(toolsNodeModules);
  const cacheDirs = [
    process.env.PLAYWRIGHT_BROWSERS_PATH,
    path.join(os.homedir(), ".cache", "ms-playwright"),
  ].filter((d) => d && fs.existsSync(d));

  const mounts = [];
  const gaps = [];
  const targets = [
    ["chromium", "chromium-"],
    ["chromium-headless-shell", "chromium_headless_shell-"],
  ];

  for (const [key, prefix] of targets) {
    const expected = revisions[key];
    if (!expected) continue;
    let mounted = false;
    for (const cacheDir of cacheDirs) {
      const exact = path.join(cacheDir, `${prefix}${expected}`);
      if (fs.existsSync(exact)) {
        mounts.push([fs.realpathSync(exact), `/browsers/${prefix}${expected}`]);
        mounted = true;
        break;
      }
      const candidates = fs.readdirSync(cacheDir)
        .filter((name) => name.startsWith(prefix) && /^\d+$/.test(name.slice(prefix.length)))
        .sort((a, b) => Number(b.slice(prefix.length)) - Number(a.slice(prefix.length)));
      if (candidates.length > 0) {
        const chosen = candidates[0];
        mounts.push([fs.realpathSync(path.join(cacheDir, chosen)), `/browsers/${prefix}${expected}`]);
        gaps.push(`browser cache remapped: mounted ${chosen} as expected ${prefix}${expected}`);
        mounted = true;
        break;
      }
    }
    if (!mounted && key === "chromium" && fs.existsSync("/usr/bin/chromium")) {
      gaps.push("Playwright browser cache missing; using system /usr/bin/chromium");
    }
  }
  return { mounts, gaps };
}

function killProcessGroup(pid) {
  if (!pid) return;
  try {
    process.kill(-pid, "SIGTERM");
  } catch (err) {
    if (err?.code !== "ESRCH") throw err;
  }
  try {
    process.kill(-pid, "SIGKILL");
  } catch (err) {
    if (err?.code !== "ESRCH") throw err;
  }
}

function runSandboxedProcess(argv, timeoutMs) {
  return new Promise((resolve, reject) => {
    const child = spawn("bwrap", argv, {
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stderr = "";
    let timedOut = false;
    child.stderr.on("data", (chunk) => {
      stderr += chunk.toString();
      if (stderr.length > 8192) stderr = stderr.slice(-8192);
    });

    const timer = setTimeout(() => {
      timedOut = true;
      killProcessGroup(child.pid);
    }, timeoutMs);

    child.on("error", (err) => {
      clearTimeout(timer);
      reject(err);
    });

    child.on("close", (code, signal) => {
      clearTimeout(timer);
      killProcessGroup(child.pid);
      if (timedOut) {
        reject(new Error(`sandboxed coverage timed out after ${timeoutMs}ms`));
        return;
      }
      if (code !== 0) {
        reject(new Error(`sandboxed coverage failed (code=${code}, signal=${signal}): ${stderr.trim()}`));
        return;
      }
      resolve();
    });
  });
}

function writeAtomicJson(filePath, data) {
  const dir = path.dirname(filePath);
  fs.mkdirSync(dir, { recursive: true });
  const tmpPath = path.join(dir, `.${path.basename(filePath)}.${process.pid}.${Date.now()}.tmp`);
  fs.writeFileSync(tmpPath, `${JSON.stringify(data, null, 2)}\n`, "utf8");
  fs.renameSync(tmpPath, filePath);
}

function findOptionalToolsNodeModules(opts) {
  const candidates = [
    opts.toolsNodeModules,
    path.join(opts.trustedDir ?? HERE, "node_modules"),
    opts.toolsDir ? path.join(opts.toolsDir, "node_modules") : null,
    process.env.ULTRON_UI_TOOLS_NODE_MODULES,
    process.env.ULTRON_UI_TOOLS_DIR ? path.join(process.env.ULTRON_UI_TOOLS_DIR, "node_modules") : null,
  ].filter(Boolean);
  for (const dir of candidates) {
    if (fs.existsSync(path.join(dir, "flashwright"))) {
      return fs.realpathSync(dir);
    }
  }
  return null;
}

function createPropertiesScratch(repo) {
  const scratch = fs.mkdtempSync(path.join(process.env.ULTRON_TMPDIR || os.tmpdir(), "ui-coverage-"));
  for (const rel of ["tmp/home", "tmp/xdg-config", "tmp/xdg-cache", "out"]) {
    fs.mkdirSync(path.join(scratch, rel), { recursive: true });
  }
  snapshotSource(repo, path.join(scratch, "app"));
  fs.writeFileSync(
    path.join(scratch, "app", ".env"),
    "VITE_APP_ENV=coverage\nVITE_API_URL=/api\nVITE_ALLOWED_HOSTS=127.0.0.1,localhost\n",
    "utf8",
  );
  return scratch;
}

function preparePropertiesSandbox(opts, timeoutMs, resolveBombadilBin) {
  const trustedDir = fs.realpathSync(opts.trustedDir ?? HERE);
  const toolsNodeModules = findOptionalToolsNodeModules({ ...opts, trustedDir });
  const browserInfo = toolsNodeModules ? findPlaywrightBrowserDirs(toolsNodeModules) : { mounts: [], gaps: [] };
  const scratch = createPropertiesScratch(opts.repo);
  const timeLimitSec = Math.min(
    opts.timeLimitSec ?? DEFAULT_PROPERTIES_TIME_LIMIT_SEC,
    Math.max(5, Math.floor((timeoutMs - 20_000) / 1000)),
  );
  const argv = buildBwrapArgv({
    nodeBin: fs.realpathSync(process.execPath),
    trustedDir,
    toolsNodeModules,
    targetNodeModules: resolveTargetNodeModules(opts),
    bombadilBin: resolveBombadilBin(opts),
    browsers: browserInfo.mounts,
    scratch,
    innerArgs: ["--properties", "--profile", opts.profile, "--time-limit-sec", String(timeLimitSec)],
  });
  return { scratch, argv, browserGaps: browserInfo.gaps };
}

async function runProperties(opts) {
  const { buildErrorPropertiesReport, finalizePropertiesReport, resolveBombadilBin } = await loadBombadil();
  const timeoutMs = Math.min(opts.timeoutMs ?? DEFAULT_PROPERTIES_TIMEOUT_MS, MAX_PROPERTIES_TIMEOUT_MS);
  let scratch = null;
  try {
    const setup = preparePropertiesSandbox(opts, timeoutMs, resolveBombadilBin);
    scratch = setup.scratch;
    await runSandboxedProcess(setup.argv, timeoutMs);

    const scratchOut = path.join(scratch, "out");
    const rawPath = path.join(scratchOut, ".raw-properties.json");
    if (!fs.existsSync(rawPath)) {
      throw new Error("sandbox completed without writing raw properties report");
    }
    const rawReport = JSON.parse(fs.readFileSync(rawPath, "utf8"));
    const report = finalizePropertiesReport(rawReport, {
      scratchOut,
      finalOut: opts.out,
      profile: opts.profile,
      extraNotes: setup.browserGaps,
    });
    writeAtomicJson(path.join(opts.out, "properties.json"), report);
    return report;
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    const report = buildErrorPropertiesReport(opts.profile, msg);
    writeAtomicJson(path.join(opts.out, "properties.json"), report);
    return report;
  } finally {
    if (scratch) fs.rmSync(scratch, { recursive: true, force: true });
  }
}

export async function run(opts) {
  if (opts.properties) {
    return runProperties(opts);
  }
  const trustedDir = fs.realpathSync(opts.trustedDir ?? HERE);
  const toolsNodeModules = resolveToolsNodeModules({ ...opts, trustedDir });
  const targetNodeModules = resolveTargetNodeModules(opts);
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const nodeBin = fs.realpathSync(process.execPath);

  const tmpBase = process.env.ULTRON_TMPDIR || os.tmpdir();
  const scratch = fs.mkdtempSync(path.join(tmpBase, "ui-coverage-"));
  const scratchApp = path.join(scratch, "app");
  const scratchTmp = path.join(scratch, "tmp");
  const scratchOut = path.join(scratch, "out");

  try {
    fs.mkdirSync(path.join(scratchTmp, "home"), { recursive: true });
    fs.mkdirSync(path.join(scratchTmp, "xdg-config"), { recursive: true });
    fs.mkdirSync(path.join(scratchTmp, "xdg-cache"), { recursive: true });
    fs.mkdirSync(scratchOut, { recursive: true });

    const snapshot = snapshotSource(opts.repo, scratchApp);
    fs.writeFileSync(
      path.join(scratchApp, ".env"),
      "VITE_APP_ENV=coverage\nVITE_API_URL=/api\nVITE_ALLOWED_HOSTS=127.0.0.1,localhost\n",
      "utf8",
    );

    const { mounts: browsers, gaps: browserGaps } = findPlaywrightBrowserDirs(toolsNodeModules);
    const innerArgs = ["--profile", opts.profile];
    if (opts.maxRoutes !== undefined) innerArgs.push("--max-routes", String(opts.maxRoutes));
    const exploreTimeMs = Math.max(5_000, timeoutMs - 20_000);
    innerArgs.push("--max-time-ms", String(exploreTimeMs));

    const argv = buildBwrapArgv({
      nodeBin,
      trustedDir,
      toolsNodeModules,
      targetNodeModules,
      browsers,
      scratch,
      innerArgs,
    });

    await runSandboxedProcess(argv, timeoutMs);

    const rawPath = path.join(scratchOut, ".raw-report.json");
    if (!fs.existsSync(rawPath)) {
      throw new Error("sandbox completed without writing raw report");
    }
    const rawReport = JSON.parse(fs.readFileSync(rawPath, "utf8"));
    const report = finalizeReport(rawReport, {
      scratchOut,
      finalOut: opts.out,
      profile: opts.profile,
      fingerprint: snapshot.fingerprint,
      snapshot,
      extraGaps: browserGaps,
    });
    writeAtomicJson(path.join(opts.out, "report.json"), report);
    return report;
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true });
  }
}

function linkAppNodeModules() {
  const depsDir = "/deps/node_modules";
  const appNm = "/app/node_modules";
  fs.mkdirSync(appNm, { recursive: true });
  for (const name of fs.readdirSync(depsDir)) {
    if (name === ".vite" || name === ".vite-temp") continue;
    const dst = path.join(appNm, name);
    if (!fs.existsSync(dst)) {
      fs.symlinkSync(path.join(depsDir, name), dst);
    }
  }
}

async function startViteServer(extraPlugins = []) {
  linkAppNodeModules();
  const req = createRequire("/app/package.json");
  const vitePkgPath = req.resolve("vite/package.json");
  const vitePkg = JSON.parse(fs.readFileSync(vitePkgPath, "utf8"));
  const esmRel = vitePkg.exports?.["."]?.import ?? vitePkg.module ?? "dist/node/index.js";
  const viteEntry = path.resolve(path.dirname(vitePkgPath), esmRel);
  const { createServer } = await import(pathToFileURL(viteEntry).href);

  const server = await createServer({
    root: "/app",
    cacheDir: "/app/node_modules/.vite",
    logLevel: "error",
    plugins: extraPlugins,
    server: {
      host: "127.0.0.1",
      port: 0,
      strictPort: false,
      open: false,
    },
  });
  await server.listen();
  const addr = server.httpServer?.address();
  if (!addr || typeof addr === "string") {
    await server.close();
    throw new Error("failed to bind local Vite server port");
  }
  return { server, baseUrl: `http://127.0.0.1:${addr.port}` };
}

function parseInnerArgs(argv) {
  let profile = "generic";
  let properties = false;
  let maxRoutes;
  let maxTimeMs;
  let timeLimitSec = DEFAULT_PROPERTIES_TIME_LIMIT_SEC;
  for (let i = 0; i < argv.length; ) {
    const flag = argv[i];
    if (flag === "--properties") {
      properties = true;
      i += 1;
      continue;
    }
    const val = argv[i + 1];
    if (flag === "--profile") profile = val;
    else if (flag === "--max-routes") maxRoutes = Number(val);
    else if (flag === "--max-time-ms") maxTimeMs = Number(val);
    else if (flag === "--time-limit-sec") timeLimitSec = Number(val);
    i += 2;
  }
  return { profile, properties, maxRoutes, maxTimeMs, timeLimitSec };
}

async function runInner(innerArgv) {
  const { profile, properties, maxRoutes, maxTimeMs, timeLimitSec } = parseInnerArgs(innerArgv);
  const bombadil = properties ? await loadBombadil() : null;
  const extraPlugins = properties ? [bombadil.createApiMockPlugin(profile)] : [];
  const { server, baseUrl } = await startViteServer(extraPlugins);
  try {
    if (properties) {
      const rawProperties = await bombadil.runBombadilInSandbox({
        baseUrl,
        profile,
        timeLimitSec,
        outDir: "/out",
        trustedDir: "/trusted/src",
      });
      fs.writeFileSync("/out/.raw-properties.json", JSON.stringify(rawProperties), "utf8");
      return;
    }
    const exploreMod = await import("/trusted/src/explore.mjs");
    const exploreOpts = { root: "/app", baseUrl, out: "/out", profile };
    if (Number.isInteger(maxRoutes) && maxRoutes > 0) exploreOpts.maxRoutes = maxRoutes;
    if (Number.isInteger(maxTimeMs) && maxTimeMs > 0) exploreOpts.maxTimeMs = maxTimeMs;
    const rawReport = await exploreMod.explore(exploreOpts);
    fs.writeFileSync("/out/.raw-report.json", JSON.stringify(rawReport), "utf8");
  } finally {
    await server.close();
  }
}

async function main() {
  const argv = process.argv.slice(2);
  if (argv[0] === "--inner") {
    await runInner(argv.slice(1));
    return;
  }
  const parsed = parseArgs(argv);
  await run(parsed);
}

const isEntry = process.argv[1] && fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));
if (isEntry) {
  main().catch((err) => {
    process.stderr.write(`${err?.stack ?? String(err)}\n`);
    process.exitCode = 1;
  });
}
