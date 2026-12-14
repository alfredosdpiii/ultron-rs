import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AelAuditSummary,
  AelFileContract,
  GraphPatch,
  OverlayEntry,
  ProjectionComparison,
  ProjectionExtraction,
  ProjectionKind,
  RevisionDiff,
  WorkbenchSnapshot,
} from "../types";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

type HttpBackendMode = "unknown" | "http" | "demo";
let httpBackendMode: HttpBackendMode = "unknown";
let activeWatchSource: EventSource | null = null;

class HttpBackendUnavailableError extends Error {}

function markDemoAndThrow(reason: string): never {
  httpBackendMode = "demo";
  throw new HttpBackendUnavailableError(reason);
}

function extractRpcError(body: unknown): string | null {
  if (
    typeof body === "object" &&
    body !== null &&
    "error" in body &&
    typeof (body as { error: unknown }).error === "string"
  ) {
    return (body as { error: string }).error;
  }
  return null;
}

async function parseRpcBody(res: Response, method: string): Promise<unknown> {
  const contentType = res.headers.get("content-type") ?? "";
  if (!contentType.toLowerCase().includes("application/json")) {
    if (httpBackendMode === "unknown") {
      markDemoAndThrow(`non-json response (${res.status})`);
    }
    throw new Error(`RPC ${method} failed with status ${res.status}`);
  }
  try {
    return await res.json();
  } catch (err) {
    if (httpBackendMode === "unknown") {
      markDemoAndThrow("invalid json response");
    }
    throw new Error(`RPC ${method} returned invalid JSON: ${String(err)}`);
  }
}

async function callHttpRpc<T>(method: string, params?: Record<string, unknown>): Promise<T> {
  if (httpBackendMode === "demo") {
    throw new HttpBackendUnavailableError("demo mode");
  }
  let res: Response;
  try {
    res = await fetch("/api/rpc", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ method, params: params ?? {} }),
    });
  } catch (err) {
    if (httpBackendMode === "unknown") {
      markDemoAndThrow("http backend unreachable");
    }
    throw err;
  }

  const body = await parseRpcBody(res, method);
  if (res.ok) {
    httpBackendMode = "http";
    return body as T;
  }

  const errorMessage = extractRpcError(body);
  if (errorMessage !== null) {
    httpBackendMode = "http";
    throw new Error(errorMessage);
  }
  if (httpBackendMode === "unknown" && res.status === 404) {
    markDemoAndThrow("rpc endpoint missing");
  }
  throw new Error(`RPC ${method} failed with status ${res.status}`);
}

async function withHttpFallback<T>(
  method: string,
  params: Record<string, unknown> | undefined,
  demoFallback: () => T,
): Promise<T> {
  try {
    return await callHttpRpc<T>(method, params);
  } catch (err) {
    if (err instanceof HttpBackendUnavailableError) {
      return demoFallback();
    }
    throw err;
  }
}

function httpAssetUrl(assetPath: string): string {
  return `/api/asset?path=${encodeURIComponent(assetPath)}`;
}

const assetCache = new Map<string, string>();
const assetInFlight = new Map<string, Promise<string | null>>();

export function getCachedAssetUrl(assetPath: string | null): string | null {
  if (!assetPath) {
    return null;
  }
  const hit = assetCache.get(assetPath);
  if (hit) {
    return hit;
  }
  if (!isTauriRuntime() && httpBackendMode === "http") {
    const url = httpAssetUrl(assetPath);
    assetCache.set(assetPath, url);
    return url;
  }
  return null;
}

export async function loadAssetDataUrl(assetPath: string | null): Promise<string | null> {
  if (!assetPath) {
    return null;
  }
  const hit = assetCache.get(assetPath);
  if (hit) {
    return hit;
  }
  if (!isTauriRuntime()) {
    return loadHttpAssetDataUrl(assetPath);
  }
  const existing = assetInFlight.get(assetPath);
  if (existing) {
    return existing;
  }
  const promise = invoke<string>("read_asset_data_url", { assetPath })
    .then((dataUrl) => {
      assetCache.set(assetPath, dataUrl);
      assetInFlight.delete(assetPath);
      return dataUrl;
    })
    .catch((err: unknown) => {
      console.error("Failed to load asset:", assetPath, err);
      assetInFlight.delete(assetPath);
      return null;
    });
  assetInFlight.set(assetPath, promise);
  return promise;
}

function loadHttpAssetDataUrl(assetPath: string): Promise<string | null> {
  if (httpBackendMode === "demo") {
    return Promise.resolve(assetPath);
  }
  if (httpBackendMode === "http") {
    const url = httpAssetUrl(assetPath);
    assetCache.set(assetPath, url);
    return Promise.resolve(url);
  }
  const existing = assetInFlight.get(assetPath);
  if (existing) {
    return existing;
  }
  const promise = withHttpFallback<string>("read_asset_data_url", { assetPath }, () => assetPath)
    .then((url) => {
      assetCache.set(assetPath, url);
      assetInFlight.delete(assetPath);
      return url;
    })
    .catch((err: unknown) => {
      console.error("Failed to load asset:", assetPath, err);
      assetInFlight.delete(assetPath);
      return null;
    });
  assetInFlight.set(assetPath, promise);
  return promise;
}

export function thumbAssetUrl(assetPath: string | null): string | null {
  return getCachedAssetUrl(assetPath);
}

export async function getDefaultRepo(): Promise<string> {
  if (!isTauriRuntime()) {
    return withHttpFallback("get_default_repo", undefined, () => "/demo/ultron-rs");
  }
  return invoke<string>("get_default_repo");
}

export async function loadSnapshot(repoPath?: string): Promise<WorkbenchSnapshot> {
  if (!isTauriRuntime()) {
    return withHttpFallback("load_snapshot", { repoPath: repoPath ?? null }, () => ({
      ...DEMO_SNAPSHOT,
      ael: demoAelState,
    }));
  }
  return invoke<WorkbenchSnapshot>("load_snapshot", { repoPath: repoPath ?? null });
}

export async function loadRevisionDiff(
  repoPath: string | undefined,
  baseRev: string,
  headRev: string,
): Promise<RevisionDiff> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "load_revision_diff",
      { repoPath: repoPath ?? null, baseRev, headRev },
      () => ({
        base_rev: baseRev,
        head_rev: headRev,
        changed_files: ["crates/workbench/src/reflexion.rs", "crates/cli/src/workbench_cli.rs"],
        added_components: ["component.workbench"],
        removed_components: [],
        touched_components: ["component.cli", "component.knowledge"],
        added_edges: [DEMO_SNAPSHOT.edges[0]],
        removed_edges: [],
        new_violations: [],
        resolved_violations: [],
        impacted_invariants: ["inv:tla:root-run:TypeOK"],
        impacted_state_machines: ["fsm:component.daemon:WorkerState"],
        touched_symbols: [],
        affected_screens: [],
        behavior_cards: [],
        projections: buildDemoProjectionComparisons(baseRev, headRev),
      }),
    );
  }
  return invoke<RevisionDiff>("load_revision_diff", {
    repoPath: repoPath ?? null,
    baseRev,
    headRev,
  });
}

export async function draftAelSpec(repoPath?: string): Promise<WorkbenchSnapshot> {
  if (!isTauriRuntime()) {
    return withHttpFallback("draft_ael_spec", { repoPath: repoPath ?? null }, () => {
      demoAelState = { ...demoAelState, spec_present: true };
      return {
        ...DEMO_SNAPSHOT,
        ael: demoAelState,
      };
    });
  }
  return invoke<WorkbenchSnapshot>("draft_ael_spec", { repoPath: repoPath ?? null });
}

export async function runAelCheck(
  repoPath?: string,
  acceptSpecChanges?: boolean,
): Promise<WorkbenchSnapshot> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "run_ael_check",
      { repoPath: repoPath ?? null, acceptSpecChanges: acceptSpecChanges ?? false },
      () => {
        const diagnostics = acceptSpecChanges
          ? demoAelState.diagnostics.filter((d) => d.rule !== "model/readonly-spec")
          : demoAelState.diagnostics;
        demoAelState = { ...demoAelState, diagnostics };
        return {
          ...DEMO_SNAPSHOT,
          ael: demoAelState,
        };
      },
    );
  }
  return invoke<WorkbenchSnapshot>("run_ael_check", {
    repoPath: repoPath ?? null,
    acceptSpecChanges: acceptSpecChanges ?? false,
  });
}

export async function runAelLock(repoPath?: string): Promise<WorkbenchSnapshot> {
  if (!isTauriRuntime()) {
    return withHttpFallback("run_ael_lock", { repoPath: repoPath ?? null }, () => {
      demoAelState = {
        ...demoAelState,
        lock_status: "ok",
        diagnostics: demoAelState.diagnostics.filter((d) => d.rule !== "drift/needs-lock"),
      };
      return {
        ...DEMO_SNAPSHOT,
        ael: demoAelState,
      };
    });
  }
  return invoke<WorkbenchSnapshot>("run_ael_lock", { repoPath: repoPath ?? null });
}

export async function getAelFileContract(
  repoPath: string | undefined,
  relPath: string,
): Promise<AelFileContract> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "get_ael_file_contract",
      { repoPath: repoPath ?? null, relPath },
      () => buildDemoFileContract(relPath),
    );
  }
  return invoke<AelFileContract>("get_ael_file_contract", {
    repoPath: repoPath ?? null,
    relPath,
  });
}

export async function loadProjectionComparison(
  repoPath: string | undefined,
  baseRev: string,
  headRev: string,
  kind?: ProjectionKind,
) {
  if (!isTauriRuntime()) {
    return withHttpFallback<ProjectionComparison[]>(
      "load_projection_comparison",
      { repoPath: repoPath ?? null, baseRev, headRev, kind: kind ?? null },
      () => buildDemoProjectionComparisons(baseRev, headRev, kind),
    );
  }
  return invoke<ProjectionComparison[]>("load_projection_comparison", {
    repoPath: repoPath ?? null,
    baseRev,
    headRev,
    kind: kind ?? null,
  });
}

export async function pinBoundary(
  repoPath: string | undefined,
  sourceId: string,
  targetId: string,
  forbid: boolean,
): Promise<WorkbenchSnapshot> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "pin_boundary",
      { repoPath: repoPath ?? null, sourceId, targetId, forbid },
      () => DEMO_SNAPSHOT,
    );
  }
  return invoke<WorkbenchSnapshot>("pin_boundary", {
    repoPath: repoPath ?? null,
    sourceId,
    targetId,
    forbid,
  });
}

export async function readSourceFile(
  repoPath: string | undefined,
  relPath: string,
): Promise<string> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "read_source_file",
      { repoPath: repoPath ?? null, relPath },
      () => `// Preview source for ${relPath}\nexport function handler() {\n  return "ok";\n}\n`,
    );
  }
  return invoke<string>("read_source_file", { repoPath: repoPath ?? null, relPath });
}

export async function triggerCapture(repoPath?: string): Promise<OverlayEntry[]> {
  if (!isTauriRuntime()) {
    return withHttpFallback(
      "trigger_capture",
      { repoPath: repoPath ?? null },
      () => DEMO_SNAPSHOT.overlays,
    );
  }
  return invoke<OverlayEntry[]>("trigger_capture", { repoPath: repoPath ?? null });
}

export async function startWatching(
  repoPath: string | undefined,
  onPatch: (patch: GraphPatch) => void,
): Promise<void> {
  if (!isTauriRuntime()) {
    if (activeWatchSource) {
      activeWatchSource.close();
      activeWatchSource = null;
    }
    if (httpBackendMode === "demo" || typeof EventSource === "undefined") {
      return;
    }
    const url = repoPath ? `/api/watch?repo=${encodeURIComponent(repoPath)}` : "/api/watch";
    const source = new EventSource(url);
    source.onmessage = (event) => {
      if (typeof event.data !== "string" || event.data.length === 0) {
        return;
      }
      const patch = JSON.parse(event.data) as GraphPatch;
      onPatch(patch);
    };
    activeWatchSource = source;
    return;
  }
  const channel = new Channel<GraphPatch>();
  channel.onmessage = onPatch;
  await invoke("start_watching", { repoPath: repoPath ?? null, onPatch: channel });
}

const DEMO_SNAPSHOT: WorkbenchSnapshot = {
  repo_name: "ultron-rs",
  repo_root: "/demo/ultron-rs",
  branch: "master",
  revision: "a1b2c3d",
  is_dirty: false,
  components: [
    {
      id: "component.cli",
      name: "CLI",
      layer: "cli",
      description: "Entrypoint binary: argument parsing, subcommand dispatch, and session boot.",
      root_path: "crates/cli",
      file_paths: ["crates/cli/src/lib.rs", "crates/cli/src/workbench_cli.rs"],
      symbols: [
        {
          id: "crates/cli/src/workbench_cli.rs::run",
          name: "run",
          kind: "function",
          file: "crates/cli/src/workbench_cli.rs",
          line: 10,
          end_line: 38,
          parent: null,
          blob_sha: "demo1",
        },
      ],
      function_edges: [],
      uses: ["component.workbench", "component.daemon"],
      forbids: ["component.storage"],
      used_by: [],
      violation_count: 0,
      overlay_kinds: ["cli_snapshot"],
    },
    {
      id: "component.workbench",
      name: "Workbench",
      layer: "domain_fsm",
      description: "Self-updating architecture engine: Reflexion rules, PR diffs, FSMs, and overlays.",
      root_path: "crates/workbench",
      file_paths: ["crates/workbench/src/lib.rs", "crates/workbench/src/reflexion.rs"],
      symbols: [],
      function_edges: [],
      uses: ["component.knowledge", "component.storage"],
      forbids: ["component.cli"],
      used_by: ["component.cli"],
      violation_count: 0,
      overlay_kinds: ["backend_flow"],
    },
    {
      id: "component.daemon",
      name: "Daemon",
      layer: "api_flow",
      description: "Per-project Unix socket supervisor coordinating sessions and workers.",
      root_path: "crates/daemon",
      file_paths: ["crates/daemon/src/server.rs"],
      symbols: [],
      function_edges: [],
      uses: ["component.storage"],
      forbids: [],
      used_by: ["component.cli"],
      violation_count: 0,
      overlay_kinds: ["backend_flow"],
    },
    {
      id: "component.knowledge",
      name: "Knowledge",
      layer: "storage_infra",
      description: "SQLite git-blob-keyed code graph storing symbols, calls, imports, and relations.",
      root_path: "crates/knowledge",
      file_paths: ["crates/knowledge/src/store.rs"],
      symbols: [],
      function_edges: [],
      uses: [],
      forbids: ["component.cli"],
      used_by: ["component.workbench"],
      violation_count: 0,
      overlay_kinds: [],
    },
    {
      id: "component.storage",
      name: "Session Store",
      layer: "storage_infra",
      description: "Durable WAL-backed SQLite journal and transactional state store.",
      root_path: "crates/durable",
      file_paths: ["crates/durable/src/transaction.rs"],
      symbols: [],
      function_edges: [],
      uses: [],
      forbids: [],
      used_by: ["component.workbench", "component.daemon"],
      violation_count: 0,
      overlay_kinds: [],
    },
  ],
  edges: [
    {
      id: "component.cli->component.workbench",
      source: "component.cli",
      target: "component.workbench",
      status: "convergent",
      provenance: "declared",
      label: "uses",
      evidence_files: ["crates/cli/src/workbench_cli.rs"],
    },
    {
      id: "component.cli->component.daemon",
      source: "component.cli",
      target: "component.daemon",
      status: "convergent",
      provenance: "declared",
      label: "uses",
      evidence_files: ["crates/cli/src/lib.rs"],
    },
    {
      id: "component.workbench->component.knowledge",
      source: "component.workbench",
      target: "component.knowledge",
      status: "convergent",
      provenance: "declared",
      label: "uses",
      evidence_files: ["crates/workbench/src/discover.rs"],
    },
    {
      id: "component.workbench->component.storage",
      source: "component.workbench",
      target: "component.storage",
      status: "convergent",
      provenance: "declared",
      label: "uses",
      evidence_files: ["crates/workbench/src/store.rs"],
    },
    {
      id: "component.daemon->component.storage",
      source: "component.daemon",
      target: "component.storage",
      status: "convergent",
      provenance: "declared",
      label: "uses",
      evidence_files: ["crates/daemon/src/server.rs"],
    },
    {
      id: "component.cli->component.storage:forbids",
      source: "component.cli",
      target: "component.storage",
      status: "convergent",
      provenance: "declared",
      label: "forbids (verified)",
      evidence_files: [],
    },
  ],
  cross_function_edges: [],
  effects: [],
  auth_boundaries: [],
  entity_flows: [],
  invariants: [
    {
      id: "inv:tla:root-run:TypeOK",
      component_ids: ["component.daemon", "component.storage"],
      title: "root-run: TypeOK",
      description: "TLA+ formal invariant verified by specs/check.sh.",
      tier: "proven",
      status: "passing",
      anchor_file: "specs/root-run.tla",
      anchor_line: 14,
      check_command: "./specs/check.sh",
    },
    {
      id: "inv:ws:no_unwrap_in_prod_src",
      component_ids: ["component.workbench", "component.cli", "component.knowledge"],
      title: "No unwrap in prod src",
      description: "Workspace invariant enforced by ultron-workspace-checks.",
      tier: "tested",
      status: "passing",
      anchor_file: "crates/workspace-checks/tests/it.rs",
      anchor_line: 236,
      check_command: "./scripts/nextest.sh -p ultron-workspace-checks",
    },
  ],
  state_machines: [
    {
      id: "fsm:component.daemon:WorkerState",
      component_id: "component.daemon",
      name: "WorkerState",
      tier: "code_enforced",
      states: ["Idle", "Running", "Draining", "Stopped"],
      transitions: [
        { from: "Idle", to: "Running", event: "dispatch", guard: null, file: "crates/daemon/src/workers.rs", line: 42 },
        { from: "Running", to: "Draining", event: "shutdown", guard: null, file: "crates/daemon/src/workers.rs", line: 68 },
        { from: "Draining", to: "Stopped", event: "drained", guard: null, file: "crates/daemon/src/workers.rs", line: 91 },
      ],
      anchor_file: "crates/daemon/src/workers.rs",
      anchor_line: 18,
    },
  ],
  overlays: [
    {
      id: "cli:workbench",
      component_id: "component.cli",
      symbol_id: "crates/cli/src/workbench_cli.rs::run",
      blob_sha: "demo1",
      kind: "cli_snapshot",
      provenance: "resolved",
      capture_mode: null,
      stubbed_deps: [],
      title: "ultron workbench",
      route_or_command: "ultron workbench --help",
      asset_path: null,
      bboxes: [],
      flow_steps: [],
      cli_flags: ["--repo", "--json", "--help"],
      stale: false,
    },
  ],
  health: {
    all_checks_pass: true,
    component_count: 5,
    edge_count: 6,
    violation_count: 0,
    cycle_count: 0,
    invariant_count: 2,
    state_machine_count: 1,
    overlay_count: 1,
    cycles: [],
  },
  ael: null,
  projections: [],
};

const DEMO_AEL: AelAuditSummary = {
  spec_present: true,
  spec_path: ".ael/",
  engine: "ael-cli",
  cli_available: true,
  cli_version: "0.1.0",
  lock_status: "missing",
  coverage_label: "public Rust symbols covered by component ownership or explicit anchors",
  spec_files: [".ael/kcl.mod", ".ael/system.k"],
  entity_counts: { component: 4, invariant: 2, constraint: 1, state: 1, interface: 1, operation: 1, flow: 1, config: 1, assumption: 1, decision: 1, tradeoff: 1 },
  owned_files: 11,
  total_files: 12,
  unowned_files: ["crates/workbench/src/scratch_metrics.rs"],
  owned_public_symbols: 34,
  total_public_symbols: 36,
  diagnostics: [
    {
      kind: "cli_rule",
      severity: "warning",
      entity_id: null,
      path: ".ael/system.k",
      line: 1,
      rule: "drift/needs-lock",
      message: "Specification lockfile .ael/ael.lock is missing.",
      fix_in_code: "Run `ael lock` to record the current .ael/ specification hash.",
      escalate_hint: null,
      doc: null,
    },
    {
      kind: "unowned_file",
      severity: "warning",
      entity_id: null,
      path: "crates/workbench/src/scratch_metrics.rs",
      line: 1,
      rule: "drift/unowned-file",
      message: "Source file is not owned by any impl.Bind glob in .ael/system.k.",
      fix_in_code: "Move file under an owned component glob or add an impl.glob() binding in .ael/system.k.",
      escalate_hint: "Confirm component ownership boundaries before broadening globs.",
      doc: null,
    },
    {
      kind: "contradictory_boundary",
      severity: "error",
      entity_id: "cli",
      path: "crates/cli/src/workbench_cli.rs",
      line: 14,
      rule: "arch/forbidden-dep",
      message: "Component `cli` imports forbidden target `storage`.",
      fix_in_code: "Route persistence calls through `workbench` or `daemon` instead of importing `crates/durable` directly.",
      escalate_hint: "If CLI truly needs direct storage access, update `comp_cli.forbids` in .ael/system.k with owner sign-off.",
      doc: null,
    },
  ],
  entities: [
    { id: "inv_journal_before_overwrite", kind: "invariant", pillar: "intent", title: "Journal synced before overwrite", category: "safety", statement: "WAL frame is fsynced before any page image overwrites durable state.", description: "Prevents torn state on sudden process crash.", rationale: "", scope: [{ kind: "component", id: "storage" }], governs: [], assumes: [{ kind: "assumption", id: "fsync_barrier" }], implements: [], uses: [], forbids: [], when_conditions: ["journal_mode in [WAL, PERSIST]"] },
    { id: "con_no_cli_storage", kind: "constraint", pillar: "intent", title: "CLI never touches storage directly", category: "boundary", statement: "All CLI commands route through workbench or daemon interfaces.", description: "", rationale: "Keeps lock ownership in one layer.", scope: [{ kind: "component", id: "cli" }], governs: [{ kind: "component", id: "storage" }], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "cli", kind: "component", pillar: "architecture", title: "CLI Entrypoint", category: "cli", statement: "Argument parsing, subcommand dispatch, and terminal boot.", description: "", rationale: "", scope: [], governs: [], assumes: [], implements: [{ kind: "interface", id: "workbench_ipc" }], uses: [{ target: { kind: "component", id: "workbench" }, purpose: "scan and diff commands", via: [{ kind: "interface", id: "workbench_ipc" }] }], forbids: [{ target: { kind: "component", id: "storage" }, reason: "Must never bypass workbench/daemon lock coordination" }], when_conditions: [] },
    { id: "workbench", kind: "component", pillar: "architecture", title: "Architecture Workbench", category: "domain", statement: "Reflexion rules, AEL verification, and multi-lens projections.", description: "", rationale: "", scope: [], governs: [], assumes: [], implements: [], uses: [{ target: { kind: "component", id: "storage" }, purpose: "persist snapshot cache", via: [] }], forbids: [{ target: { kind: "component", id: "cli" }, reason: "Core library must stay independent of CLI flag parsing" }], when_conditions: [] },
    { id: "worker_fsm", kind: "state", pillar: "architecture", title: "Worker lifecycle state", category: "fsm", statement: "Idle -> Running -> Draining -> Stopped transition machine.", description: "", rationale: "", scope: [{ kind: "component", id: "daemon" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "workbench_ipc", kind: "interface", pillar: "architecture", title: "Workbench Tauri IPC", category: "rpc", statement: "Typed command boundary for snapshot, diff, AEL draft, and projections.", description: "", rationale: "", scope: [{ kind: "component", id: "workbench" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "op_compare_projections", kind: "operation", pillar: "architecture", title: "Compare revisions across lenses", category: "query", statement: "Checkout-free extraction and rename-aware diff between base and head.", description: "", rationale: "", scope: [{ kind: "component", id: "workbench" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "flow_watch_patch", kind: "flow", pillar: "architecture", title: "Live file watch -> snapshot patch", category: "pipeline", statement: "Workspace fingerprint triggers incremental rescan and channel emit.", description: "", rationale: "", scope: [{ kind: "component", id: "workbench" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "cfg_journal_mode", kind: "config", pillar: "architecture", title: "SQLite journal mode", category: "runtime", statement: "Controls WAL vs rollback durability mode on session database.", description: "", rationale: "", scope: [{ kind: "component", id: "storage" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "fsync_barrier", kind: "assumption", pillar: "reasoning", title: "fsync acts as write barrier", category: "os", statement: "Host filesystem honors fsync ordering before rename/overwrite.", description: "", rationale: "Required for crash-safe journal replay.", scope: [{ kind: "component", id: "storage" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "dec_checkout_free_diff", kind: "decision", pillar: "reasoning", title: "Checkout-free Git blob diffs", category: "design", statement: "Read historical blobs via git object store instead of mutating worktree.", description: "", rationale: "Safe while user edits files concurrently.", scope: [{ kind: "component", id: "workbench" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
    { id: "trd_static_vs_runtime", kind: "tradeoff", pillar: "reasoning", title: "Fast static scan vs full runtime trace", category: "perf", statement: "Prefer sub-second AST + import extraction with optional replay overlays.", description: "", rationale: "Keeps interactive refresh responsive on large repos.", scope: [{ kind: "component", id: "workbench" }], governs: [], assumes: [], implements: [], uses: [], forbids: [], when_conditions: [] },
  ],
  bindings: [
    { target: { kind: "component", id: "cli" }, owns: [{ pattern: "crates/cli/src/**", purpose: "CLI subcommands" }], code: [{ symbol: "workbench_cli::run", file: "crates/cli/src/workbench_cli.rs" }], verified_by: ["crates/cli/tests/workbench_it.rs"] },
    { target: { kind: "component", id: "workbench" }, owns: [{ pattern: "crates/workbench/src/**", purpose: "Workbench analysis engine" }], code: [{ symbol: "compare_projection", file: "crates/workbench/src/projections.rs" }], verified_by: ["crates/workbench/tests/it.rs"] },
  ],
  raw_source: `import ael
import ael.ref
import ael.impl

comp_cli = ael.Component("cli") {
  title = "CLI Entrypoint"
  uses = [ael.Use(ref.component("workbench"), purpose = "scan and diff commands")]
  forbids = [ael.Forbid(ref.component("storage"), reason = "Must never bypass lock coordination")]
}

bind_cli = impl.Bind(ref.component("cli")) {
  owns = [impl.glob("crates/cli/src/**")]
  verified_by = ["crates/cli/tests/workbench_it.rs"]
}
`,
};

let demoAelState: AelAuditSummary = DEMO_AEL;

function buildDemoFileContract(relPath: string): AelFileContract {
  const matchingBindings = demoAelState.bindings.filter((b) =>
    b.code.some((c) => c.file === relPath),
  );
  const ownerIds = matchingBindings.map((b) => b.target.id);
  const ownerEntities = demoAelState.entities.filter((e) => ownerIds.includes(e.id));
  const owners = ownerEntities.map((e) => `${e.kind}:${e.id} (${e.title || e.id})`);
  const forbids = ownerEntities.flatMap((e) =>
    e.forbids.map((f) => `forbids ${f.target.kind}:${f.target.id}${f.reason ? ` — ${f.reason}` : ""}`),
  );
  const invariants = demoAelState.entities
    .filter((e) => e.kind === "invariant" && e.scope.some((s) => ownerIds.includes(s.id)))
    .map((e) => `${e.id}: ${e.statement}`);
  const verifiers = matchingBindings.flatMap((b) => b.verified_by);
  const raw_markdown = [
    `# Contract for ${relPath}`,
    owners.length > 0 ? `Owners: ${owners.join(", ")}` : "Owners: none",
    forbids.length > 0 ? `Forbids: ${forbids.join("; ")}` : "",
    verifiers.length > 0 ? `Verified by: ${verifiers.join(", ")}` : "",
  ]
    .filter(Boolean)
    .join("\n");
  return {
    path: relPath,
    available: true,
    owners,
    forbids,
    invariants,
    verifiers,
    raw_markdown,
    error: null,
  };
}

const DEMO_PROJECTION_EXTRACTIONS: ProjectionExtraction[] = [
  { kind: "architecture", title: "Architecture", description: "Components, layers, and dependency boundaries.", revision: "HEAD", entities: [], relations: [] },
];

DEMO_SNAPSHOT.ael = DEMO_AEL;
DEMO_SNAPSHOT.projections = DEMO_PROJECTION_EXTRACTIONS;

const DEMO_PROJECTION_COMPARISONS: ProjectionComparison[] = [
  {
    kind: "architecture",
    title: "Architecture",
    description: "Components, architectural layers, and Reflexion dependency boundaries.",
    base_rev: "HEAD~1",
    head_rev: "HEAD",
    entities: [
      { id: "ctrl.checkout", kind: "controller", label: "CheckoutController", group: "1. Controllers", status: { type: "unchanged" }, before: { id: "ctrl.checkout", kind: "controller", label: "CheckoutController", group: "1. Controllers", file: "src/controllers/checkout.ts", line: 12, properties: { lifetime: "Transient", interface: "Self-registered" } }, after: { id: "ctrl.checkout", kind: "controller", label: "CheckoutController", group: "1. Controllers", file: "src/controllers/checkout.ts", line: 12, properties: { lifetime: "Transient", interface: "Self-registered" } }, what_changed: [] },
      { id: "ctrl.orders", kind: "controller", label: "OrdersController", group: "1. Controllers", status: { type: "unchanged" }, before: { id: "ctrl.orders", kind: "controller", label: "OrdersController", group: "1. Controllers", file: "src/controllers/orders.ts", line: 8, properties: { lifetime: "Transient", interface: "Self-registered" } }, after: { id: "ctrl.orders", kind: "controller", label: "OrdersController", group: "1. Controllers", file: "src/controllers/orders.ts", line: 8, properties: { lifetime: "Transient", interface: "Self-registered" } }, what_changed: [] },
      { id: "svc.order", kind: "service", label: "OrderService", group: "2. Services", status: { type: "removed" }, before: { id: "svc.order", kind: "service", label: "OrderService", group: "2. Services", file: "src/services/order_service.ts", line: 1, properties: { lifetime: "Scoped", interface: "IOrderService" } }, after: null, what_changed: [] },
      { id: "svc.checkout", kind: "service", label: "CheckoutService", group: "2. Services", status: { type: "added" }, before: null, after: { id: "svc.checkout", kind: "service", label: "CheckoutService", group: "2. Services", file: "src/services/checkout_service.ts", line: 1, properties: { lifetime: "Scoped", interface: "ICheckoutService" } }, what_changed: [] },
      { id: "svc.queries", kind: "service", label: "OrderQueries", group: "2. Services", status: { type: "added" }, before: null, after: { id: "svc.queries", kind: "service", label: "OrderQueries", group: "2. Services", file: "src/services/order_queries.ts", line: 1, properties: { lifetime: "Scoped", interface: "IOrderQueries" } }, what_changed: [] },
      { id: "infra.repo", kind: "infra", label: "OrderRepository", group: "3. Infrastructure", status: { type: "modified" }, before: { id: "infra.repo", kind: "infra", label: "OrderRepository", group: "3. Infrastructure", file: "src/infra/order_repo.ts", line: 15, properties: { lifetime: "Scoped", interface: "IOrderRepository", isolation: "read_committed" } }, after: { id: "infra.repo", kind: "infra", label: "OrderRepository", group: "3. Infrastructure", file: "src/infra/order_repo.ts", line: 15, properties: { lifetime: "Scoped", interface: "IOrderRepository", isolation: "serializable" } }, what_changed: [{ field: "isolation", before: "read_committed", after: "serializable" }] },
      { id: "infra.stripe", kind: "infra", label: "StripePaymentGateway", group: "3. Infrastructure", status: { type: "renamed", previous_id: "infra.payment_adapter" }, before: { id: "infra.payment_adapter", kind: "infra", label: "PaymentAdapter", group: "3. Infrastructure", file: "src/infra/payment_adapter.ts", line: 1, properties: { lifetime: "Singleton", interface: "IPaymentGateway" } }, after: { id: "infra.stripe", kind: "infra", label: "StripePaymentGateway", group: "3. Infrastructure", file: "src/infra/stripe_gateway.ts", line: 1, properties: { lifetime: "Singleton", interface: "IPaymentGateway" } }, what_changed: [{ field: "label", before: "PaymentAdapter", after: "StripePaymentGateway" }, { field: "file", before: "src/infra/payment_adapter.ts", after: "src/infra/stripe_gateway.ts" }] },
      { id: "infra.search", kind: "infra", label: "OrderSearchIndex", group: "3. Infrastructure", status: { type: "unchanged" }, before: { id: "infra.search", kind: "infra", label: "OrderSearchIndex", group: "3. Infrastructure", file: "src/infra/search_index.ts", line: 4, properties: { lifetime: "Singleton", interface: "IOrderSearch" } }, after: { id: "infra.search", kind: "infra", label: "OrderSearchIndex", group: "3. Infrastructure", file: "src/infra/search_index.ts", line: 4, properties: { lifetime: "Singleton", interface: "IOrderSearch" } }, what_changed: [] },
    ],
    relations: [
      { id: "r1", source: "ctrl.checkout", target: "svc.order", kind: "uses", label: "uses", status: "removed", before: null, after: null, what_changed: [] },
      { id: "r2", source: "ctrl.orders", target: "svc.order", kind: "uses", label: "uses", status: "removed", before: null, after: null, what_changed: [] },
      { id: "r3", source: "svc.order", target: "infra.repo", kind: "uses", label: "uses", status: "removed", before: null, after: null, what_changed: [] },
      { id: "r4", source: "svc.order", target: "infra.stripe", kind: "uses", label: "uses", status: "removed", before: null, after: null, what_changed: [] },
      { id: "r5", source: "svc.order", target: "infra.search", kind: "uses", label: "uses", status: "removed", before: null, after: null, what_changed: [] },
      { id: "r6", source: "ctrl.checkout", target: "svc.checkout", kind: "uses", label: "uses", status: "added", before: null, after: null, what_changed: [] },
      { id: "r7", source: "svc.checkout", target: "infra.repo", kind: "uses", label: "uses", status: "added", before: null, after: null, what_changed: [] },
      { id: "r8", source: "svc.checkout", target: "infra.stripe", kind: "uses", label: "uses", status: "added", before: null, after: null, what_changed: [] },
      { id: "r9", source: "ctrl.orders", target: "svc.queries", kind: "uses", label: "uses", status: "added", before: null, after: null, what_changed: [] },
      { id: "r10", source: "svc.queries", target: "infra.search", kind: "uses", label: "uses", status: "added", before: null, after: null, what_changed: [] },
    ],
    rules: [
      { rule_id: "no_new_forbid_violations", title: "No New Boundary Violations", passed: true, severity: "info", message: "No new forbidden dependency edges introduced.", affected_ids: [] },
    ],
    summary: { added: 2, removed: 1, modified: 1, renamed: 1, unchanged: 3, added_relations: 5, removed_relations: 5 },
  },
  {
    kind: "public_api",
    title: "Public API",
    description: "Exported symbols, HTTP/RPC routes, and handler bindings.",
    base_rev: "HEAD~1",
    head_rev: "HEAD",
    entities: [
      { id: "route.checkout.create", kind: "route", label: "POST /api/v2/checkout", group: "checkout", status: { type: "added" }, before: null, after: { id: "route.checkout.create", kind: "route", label: "POST /api/v2/checkout", group: "checkout", file: "src/controllers/checkout.ts", line: 24, properties: { method: "POST", protected: "true", handler: "createCheckout" } }, what_changed: [] },
      { id: "route.orders.list", kind: "route", label: "GET /api/v2/orders", group: "orders", status: { type: "modified" }, before: { id: "route.orders.list", kind: "route", label: "GET /api/v2/orders", group: "orders", file: "src/controllers/orders.ts", line: 18, properties: { method: "GET", protected: "true", pagination: "offset" } }, after: { id: "route.orders.list", kind: "route", label: "GET /api/v2/orders", group: "orders", file: "src/controllers/orders.ts", line: 18, properties: { method: "GET", protected: "true", pagination: "cursor" } }, what_changed: [{ field: "pagination", before: "offset", after: "cursor" }] },
      { id: "sym.checkout_service", kind: "exported_symbol", label: "CheckoutService.submit", group: "checkout", status: { type: "added" }, before: null, after: { id: "sym.checkout_service", kind: "exported_symbol", label: "CheckoutService.submit", group: "checkout", file: "src/services/checkout_service.ts", line: 14, properties: { visibility: "public", signature: "(cartId: string) => Promise<Receipt>" } }, what_changed: [] },
      { id: "route.orders.get", kind: "route", label: "GET /api/v2/orders/:id", group: "orders", status: { type: "unchanged" }, before: { id: "route.orders.get", kind: "route", label: "GET /api/v2/orders/:id", group: "orders", file: "src/controllers/orders.ts", line: 42, properties: { method: "GET", protected: "true" } }, after: { id: "route.orders.get", kind: "route", label: "GET /api/v2/orders/:id", group: "orders", file: "src/controllers/orders.ts", line: 42, properties: { method: "GET", protected: "true" } }, what_changed: [] },
    ],
    relations: [
      { id: "api.r1", source: "route.checkout.create", target: "sym.checkout_service", kind: "handles", label: "handles", status: "added", before: null, after: null, what_changed: [] },
      { id: "api.r2", source: "route.orders.list", target: "route.orders.get", kind: "links_to", label: "links_to", status: "unchanged", before: null, after: null, what_changed: [] },
    ],
    rules: [
      { rule_id: "no_breaking_api_removals", title: "No Breaking Public API Removals", passed: true, severity: "info", message: "No exported symbols or routes were removed.", affected_ids: [] },
      { rule_id: "no_auth_downgrade", title: "No Auth Protection Downgrades", passed: true, severity: "info", message: "All routes maintained or strengthened auth protection.", affected_ids: [] },
    ],
    summary: { added: 2, removed: 0, modified: 1, renamed: 0, unchanged: 1, added_relations: 1, removed_relations: 0 },
  },
  {
    kind: "ael_spec",
    title: "AEL Spec",
    description: "Typed Intent, Architecture, and Reasoning entities plus ownership coverage.",
    base_rev: "HEAD~1",
    head_rev: "HEAD",
    entities: [
      { id: "ael.inv.no_direct_db", kind: "invariant", label: "no_controller_db_bypass", group: "intent", status: { type: "unchanged" }, before: { id: "ael.inv.no_direct_db", kind: "invariant", label: "no_controller_db_bypass", group: "intent", file: ".ael/system.k", line: 12, properties: { severity: "error", pillar: "intent" } }, after: { id: "ael.inv.no_direct_db", kind: "invariant", label: "no_controller_db_bypass", group: "intent", file: ".ael/system.k", line: 12, properties: { severity: "error", pillar: "intent" } }, what_changed: [] },
      { id: "ael.comp.checkout", kind: "component", label: "checkout", group: "architecture", status: { type: "added" }, before: null, after: { id: "ael.comp.checkout", kind: "component", label: "checkout", group: "architecture", file: ".ael/system.k", line: 34, properties: { owns: "src/services/checkout_service.ts", pillar: "architecture" } }, what_changed: [] },
      { id: "ael.dec.split_orders", kind: "decision", label: "split_order_queries", group: "reasoning", status: { type: "modified" }, before: { id: "ael.dec.split_orders", kind: "decision", label: "split_order_queries", group: "reasoning", file: ".ael/system.k", line: 58, properties: { status: "proposed", pillar: "reasoning" } }, after: { id: "ael.dec.split_orders", kind: "decision", label: "split_order_queries", group: "reasoning", file: ".ael/system.k", line: 58, properties: { status: "accepted", pillar: "reasoning" } }, what_changed: [{ field: "status", before: "proposed", after: "accepted" }] },
      { id: "unowned:crates/workbench/src/scratch_metrics.rs", kind: "unowned_file", label: "crates/workbench/src/scratch_metrics.rs", group: "diagnostics", status: { type: "added" }, before: null, after: { id: "unowned:crates/workbench/src/scratch_metrics.rs", kind: "unowned_file", label: "crates/workbench/src/scratch_metrics.rs", group: "diagnostics", file: "crates/workbench/src/scratch_metrics.rs", line: null, properties: { diagnostic: "unowned_file" } }, what_changed: [] },
    ],
    relations: [
      { id: "ael.r1", source: "ael.dec.split_orders", target: "ael.comp.checkout", kind: "justifies", label: "justifies", status: "added", before: null, after: null, what_changed: [] },
    ],
    rules: [
      { rule_id: "no_unowned_files", title: "No Unowned Source Files", passed: false, severity: "warning", message: "1 file(s) remain unowned in AEL spec.", affected_ids: ["unowned:crates/workbench/src/scratch_metrics.rs"] },
    ],
    summary: { added: 2, removed: 0, modified: 1, renamed: 0, unchanged: 1, added_relations: 1, removed_relations: 0 },
  },
  {
    kind: "state_and_flows",
    title: "State & Flows",
    description: "Finite state machines, auth boundaries, and observed side effects.",
    base_rev: "HEAD~1",
    head_rev: "HEAD",
    entities: [
      { id: "fsm.order_lifecycle", kind: "state_machine", label: "OrderLifecycle", group: "checkout", status: { type: "modified" }, before: { id: "fsm.order_lifecycle", kind: "state_machine", label: "OrderLifecycle", group: "checkout", file: "src/services/checkout_service.ts", line: 4, properties: { states: "pending, paid, shipped" } }, after: { id: "fsm.order_lifecycle", kind: "state_machine", label: "OrderLifecycle", group: "checkout", file: "src/services/checkout_service.ts", line: 4, properties: { states: "pending, authorized, paid, shipped" } }, what_changed: [{ field: "states", before: "pending, paid, shipped", after: "pending, authorized, paid, shipped" }] },
      { id: "auth.checkout_submit", kind: "auth_boundary", label: "POST /api/v2/checkout", group: "checkout", status: { type: "added" }, before: null, after: { id: "auth.checkout_submit", kind: "auth_boundary", label: "POST /api/v2/checkout", group: "checkout", file: "src/controllers/checkout.ts", line: 24, properties: { protected: "true", guard: "requireSession" } }, what_changed: [] },
      { id: "effect.stripe_charge", kind: "side_effect", label: "Stripe.charges.create", group: "infra", status: { type: "added" }, before: null, after: { id: "effect.stripe_charge", kind: "side_effect", label: "Stripe.charges.create", group: "infra", file: "src/infra/stripe_gateway.ts", line: 29, properties: { channel: "external_http", idempotent: "true" } }, what_changed: [] },
      { id: "auth.orders_read", kind: "auth_boundary", label: "GET /api/v2/orders", group: "orders", status: { type: "unchanged" }, before: { id: "auth.orders_read", kind: "auth_boundary", label: "GET /api/v2/orders", group: "orders", file: "src/controllers/orders.ts", line: 18, properties: { protected: "true", guard: "requireSession" } }, after: { id: "auth.orders_read", kind: "auth_boundary", label: "GET /api/v2/orders", group: "orders", file: "src/controllers/orders.ts", line: 18, properties: { protected: "true", guard: "requireSession" } }, what_changed: [] },
    ],
    relations: [
      { id: "sf.r1", source: "auth.checkout_submit", target: "fsm.order_lifecycle", kind: "guards", label: "guards", status: "added", before: null, after: null, what_changed: [] },
      { id: "sf.r2", source: "fsm.order_lifecycle", target: "effect.stripe_charge", kind: "triggers", label: "triggers", status: "added", before: null, after: null, what_changed: [] },
    ],
    rules: [
      { rule_id: "no_auth_downgrade", title: "No Auth Protection Downgrades", passed: true, severity: "info", message: "All routes maintained or strengthened auth protection.", affected_ids: [] },
    ],
    summary: { added: 2, removed: 0, modified: 1, renamed: 0, unchanged: 1, added_relations: 2, removed_relations: 0 },
  },
  {
    kind: "ci_and_verify",
    title: "CI & Verify",
    description: "CI workflow jobs, formal models, and automated verification targets.",
    base_rev: "HEAD~1",
    head_rev: "HEAD",
    entities: [
      { id: "ci.cargo_test", kind: "ci_job", label: "ci / cargo-test", group: "ci.yml", status: { type: "unchanged" }, before: { id: "ci.cargo_test", kind: "ci_job", label: "ci / cargo-test", group: "ci.yml", file: ".github/workflows/ci.yml", line: 18, properties: { runner: "ubuntu-latest", command: "cargo test --workspace" } }, after: { id: "ci.cargo_test", kind: "ci_job", label: "ci / cargo-test", group: "ci.yml", file: ".github/workflows/ci.yml", line: 18, properties: { runner: "ubuntu-latest", command: "cargo test --workspace" } }, what_changed: [] },
      { id: "ci.workbench_build", kind: "ci_job", label: "ci / workbench-typecheck", group: "ci.yml", status: { type: "added" }, before: null, after: { id: "ci.workbench_build", kind: "ci_job", label: "ci / workbench-typecheck", group: "ci.yml", file: ".github/workflows/ci.yml", line: 44, properties: { runner: "ubuntu-latest", command: "tsc --noEmit && vite build" } }, what_changed: [] },
      { id: "formal.order_fsm", kind: "formal_spec", label: "specs/OrderLifecycle.tla", group: "formal", status: { type: "modified" }, before: { id: "formal.order_fsm", kind: "formal_spec", label: "specs/OrderLifecycle.tla", group: "formal", file: "specs/OrderLifecycle.tla", line: 1, properties: { checker: "tlc", invariants: "NoDoubleCharge" } }, after: { id: "formal.order_fsm", kind: "formal_spec", label: "specs/OrderLifecycle.tla", group: "formal", file: "specs/OrderLifecycle.tla", line: 1, properties: { checker: "tlc", invariants: "NoDoubleCharge, AuthorizedBeforePaid" } }, what_changed: [{ field: "invariants", before: "NoDoubleCharge", after: "NoDoubleCharge, AuthorizedBeforePaid" }] },
      { id: "inv.checkout_verified", kind: "invariant", label: "checkout_atomic_settlement", group: "invariants", status: { type: "added" }, before: null, after: { id: "inv.checkout_verified", kind: "invariant", label: "checkout_atomic_settlement", group: "invariants", file: ".ael/system.k", line: 22, properties: { verified_by: "specs/OrderLifecycle.tla" } }, what_changed: [] },
    ],
    relations: [
      { id: "ci.r1", source: "formal.order_fsm", target: "inv.checkout_verified", kind: "verifies", label: "verifies", status: "added", before: null, after: null, what_changed: [] },
    ],
    rules: [
      { rule_id: "no_removed_verify_checks", title: "No Verification Checks Removed", passed: true, severity: "info", message: "No CI jobs, formal specs, or verification suites were removed.", affected_ids: [] },
    ],
    summary: { added: 2, removed: 0, modified: 1, renamed: 0, unchanged: 1, added_relations: 1, removed_relations: 0 },
  },
];

function buildDemoProjectionComparisons(baseRev: string, headRev: string, kind?: ProjectionKind) {
  const mapped = DEMO_PROJECTION_COMPARISONS.map((item) => ({ ...item, base_rev: baseRev, head_rev: headRev }));
  return kind ? mapped.filter((item) => item.kind === kind) : mapped;
}
