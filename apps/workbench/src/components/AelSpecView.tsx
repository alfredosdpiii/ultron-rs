import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  FileCode2,
  Lock,
  Play,
  ShieldAlert,
  Sparkles,
  X,
} from "lucide-react";
import { draftAelSpec, getAelFileContract, runAelCheck, runAelLock } from "../api/tauri";
import type {
  AelAuditSummary,
  AelCodeBinding,
  AelDiagnostic,
  AelEntity,
  AelEntityKind,
  AelFileContract,
  AelRef,
  ComponentNode,
  WorkbenchSnapshot,
} from "../types";

interface AelSpecViewProps {
  repoPath: string | undefined;
  snapshot: WorkbenchSnapshot;
  searchQuery?: string;
  onSnapshotUpdate: (snapshot: WorkbenchSnapshot) => void;
}

type VisualCategory = "intent" | "architecture" | "behavior" | "reasoning";

const CATEGORY_ORDER: ReadonlyArray<VisualCategory> = ["intent", "architecture", "behavior", "reasoning"];

const CATEGORY_META: Record<VisualCategory, { label: string; color: string; tint: string; border: string }> = {
  intent: { label: "Intent", color: "#a78bda", tint: "#1c1726", border: "#443661" },
  architecture: { label: "Architecture", color: "#6fa8f0", tint: "#141d29", border: "#2c4666" },
  behavior: { label: "Behavior", color: "#4cc9a0", tint: "#12231e", border: "#255245" },
  reasoning: { label: "Reasoning", color: "#d9a83a", tint: "#241e12", border: "#574623" },
};

const KIND_CATEGORY: Record<AelEntityKind, VisualCategory> = {
  invariant: "intent",
  constraint: "intent",
  requirement: "intent",
  measure: "intent",
  component: "architecture",
  state: "architecture",
  interface: "architecture",
  operation: "behavior",
  flow: "behavior",
  config: "behavior",
  assumption: "reasoning",
  tradeoff: "reasoning",
  decision: "reasoning",
};

const KIND_DISPLAY: Record<AelEntityKind, string> = {
  invariant: "ael.Invariant",
  constraint: "ael.Constraint",
  requirement: "ael.Requirement",
  measure: "ael.Measure",
  component: "ael.Component",
  state: "ael.State",
  interface: "ael.Interface",
  operation: "ael.Operation",
  flow: "ael.Flow",
  config: "ael.Config",
  assumption: "ael.Assumption",
  tradeoff: "ael.Tradeoff",
  decision: "ael.Decision",
};

const DIAGNOSTIC_LABELS: Record<AelDiagnostic["kind"], string> = {
  unowned_file: "Unowned File",
  dangling_ref: "Dangling Ref",
  contradictory_boundary: "Contradictory Boundary",
  missing_binding_target: "Missing Binding Target",
  unverified_invariant: "Unverified Invariant",
  cli_rule: "AEL Rule",
};

type AelActionKind = "draft" | "check" | "accept" | "lock";

type AelActionState =
  | { status: "idle" }
  | { status: "running"; action: AelActionKind }
  | { status: "error"; action: AelActionKind; message: string };

type FileContractState =
  | { status: "idle" }
  | { status: "loading"; path: string }
  | { status: "loaded"; path: string; contract: AelFileContract }
  | { status: "error"; path: string; message: string };

function formatRef(ref: AelRef) {
  return `ref.${ref.kind}("${ref.id}")${ref.member ? `.${ref.member}` : ""}`;
}

function ratioPct(done: number, total: number) {
  return total <= 0 ? 100 : Math.min(100, Math.round((done / total) * 100));
}

function CoverageMeter(props: {
  label: string;
  covered: number;
  total: number;
  accent: string;
  tooltip?: string | null;
}) {
  const pct = ratioPct(props.covered, props.total);
  return (
    <div
      title={props.tooltip ?? undefined}
      className="flex min-w-44 flex-col gap-1 rounded border border-[#272724] bg-[#151513] px-3 py-1.5"
    >
      <div className="flex items-center justify-between gap-2 text-[11px]">
        <span className="text-[#8d887f]">{props.label}</span>
        <span className="font-mono text-[#ece8e0]">{props.covered}/{props.total} ({pct}%)</span>
      </div>
      <div className="h-1.5 w-full overflow-hidden rounded-full bg-[#242421]">
        <div style={{ width: `${pct}%`, backgroundColor: props.accent }} className="h-full rounded-full transition-all" />
      </div>
    </div>
  );
}

function SpecPresenceBadge(props: { present: boolean; path: string; cliAvailable?: boolean }) {
  const cls = props.present
    ? "border-[#255245] bg-[#12231e] text-[#4cc9a0]"
    : "border-[#574623] bg-[#241e12] text-[#d9a83a]";
  const missingLabel = props.cliAvailable ? "Synthesized (no .ael/ spec)" : "Synthesized (no .ultron/spec.ael)";
  return (
    <div className={`flex items-center gap-1.5 rounded border px-2.5 py-1.5 font-mono text-xs ${cls}`}>
      {props.present ? <CheckCircle2 className="h-3.5 w-3.5" /> : <AlertTriangle className="h-3.5 w-3.5" />}
      <span>{props.present ? props.path : missingLabel}</span>
    </div>
  );
}

function EngineBadge(props: { engine?: string; cliAvailable?: boolean; cliVersion?: string | null }) {
  if (props.engine === "ael-cli") {
    return (
      <div className="flex items-center gap-1.5 rounded border border-[#1f3b2a] bg-[#101c15] px-2.5 py-1.5 font-mono text-xs text-[#7dc991]">
        <span>@0xff-ai/ael v{props.cliVersion ?? "0.1"}</span>
      </div>
    );
  }
  if (props.cliAvailable) {
    return (
      <div className="flex items-center gap-1.5 rounded border border-[#574623] bg-[#241e12] px-2.5 py-1.5 font-mono text-xs text-[#fbbf24]">
        <span>ael CLI ready · Built-in preview</span>
      </div>
    );
  }
  return (
    <div className="flex items-center gap-1.5 rounded border border-[#2e2d29] bg-[#1a1a18] px-2.5 py-1.5 font-mono text-xs text-[#9c968c]">
      <span>Built-in · npm i -g @0xff-ai/ael</span>
    </div>
  );
}

function LockStatusBadge(props: { lockStatus?: string | null }) {
  const isOk = props.lockStatus === "ok";
  const cls = isOk
    ? "border-[#255245] bg-[#12231e] text-[#4cc9a0]"
    : "border-[#574623] bg-[#241e12] text-[#fbbf24]";
  return (
    <div className={`flex items-center gap-1.5 rounded border px-2.5 py-1.5 font-mono text-xs ${cls}`}>
      <Lock className="h-3 w-3" />
      <span>lock: {isOk ? "ok" : (props.lockStatus ?? "missing")}</span>
    </div>
  );
}

function primaryDraftLabel(ael: AelAuditSummary, runningDraft: boolean): string {
  if (runningDraft) return "Working…";
  if (!ael.spec_present && ael.cli_available) return "Init .ael/ with AEL CLI";
  if (ael.spec_present && ael.engine === "ael-cli") return "Re-draft .ael/system.k";
  return "Draft spec from Scan";
}

function AelStatusBadges(props: { ael: AelAuditSummary }) {
  const { ael } = props;
  const diagCount = ael.diagnostics.length;
  const diagCls = diagCount === 0 ? "border-[#1f3b2a] bg-[#101c15] text-[#7dc991]" : "border-[#574623] bg-[#241e12] text-[#fbbf24]";
  return (
    <div className="flex flex-wrap items-center gap-2.5">
      <EngineBadge engine={ael.engine} cliAvailable={ael.cli_available} cliVersion={ael.cli_version} />
      {ael.engine === "ael-cli" && <LockStatusBadge lockStatus={ael.lock_status} />}
      <SpecPresenceBadge present={ael.spec_present} path={ael.spec_path} cliAvailable={ael.cli_available} />
      <CoverageMeter label="Owned Files" covered={ael.owned_files} total={ael.total_files} accent="#4cc9a0" />
      <CoverageMeter
        label="Public Symbols"
        covered={ael.owned_public_symbols}
        total={ael.total_public_symbols}
        accent="#6fa8f0"
        tooltip={ael.coverage_label}
      />
      <div className={`flex items-center gap-1.5 rounded border px-2.5 py-1.5 font-mono text-xs ${diagCls}`}>
        <ShieldAlert className="h-3.5 w-3.5" />
        <span>Diagnostics: {diagCount}</span>
      </div>
    </div>
  );
}

function AelHeaderActions(props: {
  ael: AelAuditSummary;
  runningAction: AelActionKind | null;
  onDraft: () => void;
  onCheck: (acceptSpecChanges: boolean) => void;
  onLock: () => void;
}) {
  const isCli = props.ael.engine === "ael-cli";
  const busy = props.runningAction !== null;
  const hasReadonlySpec = props.ael.diagnostics.some((d) => d.rule === "model/readonly-spec");
  return (
    <div className="flex flex-wrap items-center gap-2">
      {isCli && (
        <button
          type="button"
          disabled={busy}
          onClick={() => props.onCheck(false)}
          className="flex items-center gap-1.5 rounded border border-[#2c4666] bg-[#141d29] px-3 py-1.5 font-mono text-xs text-[#6fa8f0] hover:bg-[#1a2636] disabled:opacity-50"
        >
          <Play className={`h-3 w-3 ${props.runningAction === "check" ? "animate-pulse" : ""}`} />
          {props.runningAction === "check" ? "Checking…" : "Run ael check"}
        </button>
      )}
      {isCli && hasReadonlySpec && (
        <button
          type="button"
          disabled={busy}
          onClick={() => props.onCheck(true)}
          className="flex items-center gap-1.5 rounded border border-[#255245] bg-[#12231e] px-3 py-1.5 font-mono text-xs text-[#4cc9a0] hover:bg-[#173028] disabled:opacity-50"
        >
          <CheckCircle2 className={`h-3.5 w-3.5 ${props.runningAction === "accept" ? "animate-pulse" : ""}`} />
          {props.runningAction === "accept" ? "Accepting…" : "Accept .ael/"}
        </button>
      )}
      {isCli && props.ael.lock_status !== "ok" && (
        <button
          type="button"
          disabled={busy}
          onClick={props.onLock}
          className="flex items-center gap-1.5 rounded border border-[#574623] bg-[#241e12] px-3 py-1.5 font-mono text-xs text-[#fbbf24] hover:bg-[#2f2717] disabled:opacity-50"
        >
          <Lock className={`h-3 w-3 ${props.runningAction === "lock" ? "animate-pulse" : ""}`} />
          {props.runningAction === "lock" ? "Locking…" : "Run ael lock"}
        </button>
      )}
      <button
        type="button"
        disabled={busy}
        onClick={props.onDraft}
        className="flex items-center gap-1.5 rounded border border-[#3a3834] bg-[#ece8e0] px-3 py-1.5 text-xs font-medium text-[#111110] hover:bg-white disabled:opacity-50"
      >
        <Sparkles className={`h-3.5 w-3.5 ${props.runningAction === "draft" ? "animate-pulse" : ""}`} />
        {primaryDraftLabel(props.ael, props.runningAction === "draft")}
      </button>
    </div>
  );
}

function AelHeaderStrip(props: {
  ael: AelAuditSummary;
  runningAction: AelActionKind | null;
  onDraft: () => void;
  onCheck: (acceptSpecChanges: boolean) => void;
  onLock: () => void;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#252522] bg-[#121211] px-4 py-3">
      <AelStatusBadges ael={props.ael} />
      <AelHeaderActions
        ael={props.ael}
        runningAction={props.runningAction}
        onDraft={props.onDraft}
        onCheck={props.onCheck}
        onLock={props.onLock}
      />
    </div>
  );
}

function CategoryFilterBar(props: { selected: VisualCategory | "all"; counts: Record<VisualCategory, number>; total: number; onSelect: (cat: VisualCategory | "all") => void }) {
  return (
    <div className="flex flex-wrap items-center gap-2 border-b border-[#222220] bg-[#111110] px-4 py-2">
      <button
        type="button"
        onClick={() => props.onSelect("all")}
        className={`rounded border px-2.5 py-1 text-xs transition-colors ${
          props.selected === "all" ? "border-[#ece8e0] bg-[#ece8e0] font-medium text-[#111110]" : "border-[#2a2a27] bg-[#161614] text-[#9c968c] hover:text-[#ece8e0]"
        }`}
      >
        All ({props.total})
      </button>
      {CATEGORY_ORDER.map((cat) => {
        const meta = CATEGORY_META[cat];
        const active = props.selected === cat;
        return (
          <button
            key={cat}
            type="button"
            onClick={() => props.onSelect(cat)}
            style={active ? { borderColor: meta.color, backgroundColor: meta.tint, color: meta.color } : undefined}
            className={`flex items-center gap-1.5 rounded border px-2.5 py-1 text-xs transition-colors ${
              active ? "font-medium" : "border-[#2a2a27] bg-[#161614] text-[#b8b3a8] hover:border-[#4b4843]"
            }`}
          >
            <span style={{ backgroundColor: meta.color }} className="h-2 w-2 rounded-full" />
            <span>{meta.label}</span>
            <span className="font-mono text-[10px] opacity-75">{props.counts[cat]}</span>
          </button>
        );
      })}
    </div>
  );
}

function RefChipRow(props: { label: string; refs: AelRef[] }) {
  if (props.refs.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-1">
      <span className="font-mono text-[10px] text-[#6f6b64]">{props.label}:</span>
      {props.refs.map((ref) => {
        const formatted = formatRef(ref);
        return (
          <span key={formatted} className="rounded border border-[#2c2b28] bg-[#1b1b18] px-1.5 py-0.5 font-mono text-[10px] text-[#c7c2b8]">
            {formatted}
          </span>
        );
      })}
    </div>
  );
}

function RulesPreview(props: { entity: AelEntity }) {
  if (props.entity.uses.length === 0 && props.entity.forbids.length === 0) return null;
  return (
    <div className="mt-2 space-y-1 border-t border-white/5 pt-2">
      {props.entity.uses.map((rule) => (
        <div key={`${rule.target.id}-${rule.purpose}`} className="rounded border border-[#22362a] bg-[#101c15] px-2 py-1 font-mono text-[10px] text-[#9ee0b3]">
          <span className="text-[#4cc9a0]">uses</span> {formatRef(rule.target)}
          {rule.via.length > 0 && <span className="text-[#6fa8f0]"> via {rule.via.map(formatRef).join(", ")}</span>}
          {rule.purpose && <span className="text-[#8d887f]"> · {rule.purpose}</span>}
        </div>
      ))}
      {props.entity.forbids.map((rule) => (
        <div key={`${rule.target.id}-${rule.reason}`} className="rounded border border-[#4b2323] bg-[#241314] px-2 py-1 font-mono text-[10px] text-[#fca5a5]">
          <span className="font-semibold text-[#f87171]">forbids</span> {formatRef(rule.target)}
          {rule.reason && <span className="text-[#d6a3a3]"> · {rule.reason}</span>}
        </div>
      ))}
    </div>
  );
}

function BindingPreview(props: { bindings: AelCodeBinding[] }) {
  if (props.bindings.length === 0) return null;
  const owns = props.bindings.flatMap((b) => b.owns);
  const code = props.bindings.flatMap((b) => b.code);
  const tests = props.bindings.flatMap((b) => b.verified_by);
  return (
    <div className="mt-2 space-y-1 border-t border-white/5 pt-2 font-mono text-[10px] text-[#9c968c]">
      {owns.length > 0 && (
        <div className="flex flex-wrap gap-1">
          <span className="text-[#6f6b64]">owns:</span>
          {owns.map((g) => (
            <span key={g.pattern} className="rounded bg-[#1e1e1b] px-1.5 py-0.5 text-[#c7c2b8]">{g.pattern}</span>
          ))}
        </div>
      )}
      {code.length > 0 && (
        <div className="flex flex-wrap gap-1">
          <span className="text-[#6f6b64]">code:</span>
          {code.slice(0, 3).map((c) => (
            <span key={`${c.file}::${c.symbol}`} className="rounded bg-[#1e1e1b] px-1.5 py-0.5 text-[#6fa8f0]">{c.symbol}</span>
          ))}
        </div>
      )}
      {tests.length > 0 && (
        <div className="flex flex-wrap gap-1">
          <span className="text-[#6f6b64]">verified_by:</span>
          {tests.map((t) => (
            <span key={t} className="rounded bg-[#101c15] px-1.5 py-0.5 text-[#7dc991]">{t}</span>
          ))}
        </div>
      )}
    </div>
  );
}

function AelEntityCard(props: { entity: AelEntity; bindings: AelCodeBinding[]; onInspect: () => void }) {
  const meta = CATEGORY_META[KIND_CATEGORY[props.entity.kind]];
  return (
    <button
      type="button"
      onClick={props.onInspect}
      style={{ borderColor: meta.border }}
      className="flex flex-col rounded-md border bg-[#141413] p-3 text-left transition-colors hover:bg-[#191917]"
    >
      <div className="flex items-center justify-between gap-2">
        <span style={{ color: meta.color, backgroundColor: meta.tint }} className="rounded px-1.5 py-0.5 font-mono text-[10px] font-medium">
          {KIND_DISPLAY[props.entity.kind]}
        </span>
        {props.entity.category && (
          <span className="rounded border border-[#2a2a27] bg-[#1a1a18] px-1.5 py-0.5 font-mono text-[9px] text-[#8d887f]">
            {props.entity.category}
          </span>
        )}
      </div>
      <div className="mt-2 font-mono text-xs font-semibold text-[#ece8e0]">{props.entity.title || props.entity.id}</div>
      <div className="font-mono text-[10px] text-[#6f6b64]">{props.entity.id}</div>
      {props.entity.statement && <p className="mt-1.5 text-xs leading-relaxed text-[#c7c2b8]">{props.entity.statement}</p>}
      {props.entity.rationale && <p className="mt-1 text-[11px] italic text-[#8d887f]">{props.entity.rationale}</p>}
      <div className="mt-2 space-y-1">
        <RefChipRow label="scope" refs={props.entity.scope} />
        <RefChipRow label="governs" refs={props.entity.governs} />
        <RefChipRow label="assumes" refs={props.entity.assumes} />
        <RefChipRow label="implements" refs={props.entity.implements} />
      </div>
      <RulesPreview entity={props.entity} />
      <BindingPreview bindings={props.bindings} />
    </button>
  );
}

function useMountEffect(effect: () => void | (() => void)) {
  useEffect(effect, []);
}

function ContractFieldList(props: { label: string; items: string[]; accent: string }) {
  if (props.items.length === 0) return null;
  return (
    <div className="space-y-1">
      <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">{props.label}</div>
      <div className="flex flex-wrap gap-1">
        {props.items.map((item) => (
          <span key={item} className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${props.accent}`}>
            {item}
          </span>
        ))}
      </div>
    </div>
  );
}

function ContractDetailsBox(props: { contract: AelFileContract }) {
  const { contract } = props;
  const hasStructured =
    contract.owners.length > 0 ||
    contract.forbids.length > 0 ||
    contract.invariants.length > 0 ||
    contract.verifiers.length > 0;
  return (
    <div className="space-y-2 rounded border border-[#272724] bg-[#0e0e0d] p-3">
      <div className="flex items-center justify-between gap-2 font-mono text-[11px] text-[#ece8e0]">
        <span>{contract.path}</span>
        <span className="text-[10px] text-[#4cc9a0]">
          {contract.available ? "contract active" : "unavailable"}
        </span>
      </div>
      <ContractFieldList label="Owners" items={contract.owners} accent="border-[#2c4666] bg-[#141d29] text-[#6fa8f0]" />
      <ContractFieldList label="Forbids" items={contract.forbids} accent="border-[#4b2323] bg-[#241314] text-[#fca5a5]" />
      <ContractFieldList label="Invariants" items={contract.invariants} accent="border-[#443661] bg-[#1c1726] text-[#a78bda]" />
      <ContractFieldList label="Verifiers" items={contract.verifiers} accent="border-[#1f3b2a] bg-[#101c15] text-[#7dc991]" />
      {!hasStructured && (
        <div className="font-mono text-[10px] text-[#8d887f]">
          {contract.raw_markdown || "No contract clauses reported for this file."}
        </div>
      )}
    </div>
  );
}

function FileContractStatus(props: { state: FileContractState }) {
  const { state } = props;
  if (state.status === "idle") return null;
  if (state.status === "loading") {
    return (
      <div className="rounded border border-[#272724] bg-[#0e0e0d] px-3 py-2 font-mono text-[11px] text-[#8d887f]">
        Loading ael contract for {state.path}…
      </div>
    );
  }
  if (state.status === "error") {
    return (
      <div className="rounded border border-[#4b2323] bg-[#211212] px-3 py-2 font-mono text-[11px] text-[#fca5a5]">
        {state.message}
      </div>
    );
  }
  return <ContractDetailsBox contract={state.contract} />;
}

async function resolveFileContract(
  repoPath: string | undefined,
  relPath: string,
): Promise<FileContractState> {
  try {
    const contract = await getAelFileContract(repoPath, relPath);
    if (contract.error) {
      return { status: "error", path: relPath, message: contract.error };
    }
    return { status: "loaded", path: relPath, contract };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { status: "error", path: relPath, message };
  }
}

function FileContractSection(props: { repoPath: string | undefined; files: string[] }) {
  const [state, setState] = useState<FileContractState>({ status: "idle" });
  const reqIdRef = useRef(0);
  const activePath = state.status === "idle" ? null : state.path;

  const handleSelectFile = async (relPath: string) => {
    if (activePath === relPath) {
      setState({ status: "idle" });
      return;
    }
    const reqId = reqIdRef.current + 1;
    reqIdRef.current = reqId;
    setState({ status: "loading", path: relPath });
    const next = await resolveFileContract(props.repoPath, relPath);
    if (reqIdRef.current === reqId) setState(next);
  };

  return (
    <div className="space-y-2 border-t border-white/5 pt-2.5">
      <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">
        Live File Contracts (ael contract)
      </div>
      <div className="flex flex-wrap gap-1.5">
        {props.files.map((file) => (
          <button
            key={file}
            type="button"
            onClick={() => void handleSelectFile(file)}
            className={`flex items-center gap-1 rounded border px-2 py-0.5 font-mono text-[10px] transition-colors ${
              activePath === file
                ? "border-[#2c4666] bg-[#141d29] text-[#6fa8f0]"
                : "border-[#2a2a27] bg-[#1a1a18] text-[#c7c2b8] hover:border-[#4b4843] hover:text-[#ece8e0]"
            }`}
          >
            <FileCode2 className="h-3 w-3" />
            <span>{file}</span>
          </button>
        ))}
      </div>
      <FileContractStatus state={state} />
    </div>
  );
}

const MAX_BOUND_FILES = 12;

function matchesOwnedGlob(filePath: string, pattern: string): boolean {
  const normalized = pattern.replace(/^\.\//, "");
  const doubleStarIdx = normalized.indexOf("/**");
  if (doubleStarIdx !== -1) {
    return filePath.startsWith(normalized.slice(0, doubleStarIdx + 1));
  }
  const singleStarIdx = normalized.indexOf("/*");
  if (singleStarIdx !== -1) {
    return filePath.startsWith(normalized.slice(0, singleStarIdx + 1));
  }
  if (normalized === "**" || normalized === "*") {
    return true;
  }
  return filePath === normalized;
}

function collectOwnedFiles(
  patterns: string[],
  components: ComponentNode[],
  seen: Set<string>,
): void {
  if (patterns.length === 0) return;
  for (const filePath of components.flatMap((component) => component.file_paths)) {
    if (seen.size >= MAX_BOUND_FILES) return;
    if (seen.has(filePath)) continue;
    if (patterns.some((pattern) => matchesOwnedGlob(filePath, pattern))) {
      seen.add(filePath);
    }
  }
}

function collectBoundFiles(bindings: AelCodeBinding[], components: ComponentNode[]): string[] {
  const seen = new Set<string>();
  for (const sym of bindings.flatMap((binding) => binding.code)) {
    if (seen.size >= MAX_BOUND_FILES) break;
    if (sym.file) seen.add(sym.file);
  }
  const patterns = bindings.flatMap((binding) => binding.owns.map((own) => own.pattern).filter(Boolean));
  collectOwnedFiles(patterns, components, seen);
  return Array.from(seen);
}

function EntityDetailBody(props: {
  entity: AelEntity;
  bindings: AelCodeBinding[];
  components: ComponentNode[];
  repoPath: string | undefined;
  isCliEngine: boolean;
}) {
  const { entity } = props;
  const boundFiles = useMemo(
    () => collectBoundFiles(props.bindings, props.components),
    [props.bindings, props.components],
  );
  return (
    <div className="space-y-3 overflow-y-auto px-5 py-4 text-xs text-[#d6d2c9]">
      {entity.statement && (
        <div>
          <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">Statement</div>
          <p className="mt-1 leading-relaxed">{entity.statement}</p>
        </div>
      )}
      {entity.description && (
        <div>
          <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">Description</div>
          <p className="mt-1 leading-relaxed text-[#c7c2b8]">{entity.description}</p>
        </div>
      )}
      {entity.rationale && (
        <div>
          <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">Rationale</div>
          <p className="mt-1 leading-relaxed text-[#d9a83a]">{entity.rationale}</p>
        </div>
      )}
      {entity.when_conditions.length > 0 && (
        <div>
          <div className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">When Conditions</div>
          <div className="mt-1 flex flex-wrap gap-1.5">
            {entity.when_conditions.map((cond) => (
              <span key={cond} className="rounded border border-[#2e2d29] bg-[#1a1a18] px-2 py-0.5 font-mono text-[11px] text-[#c7c2b8]">{cond}</span>
            ))}
          </div>
        </div>
      )}
      <div className="space-y-1.5">
        <RefChipRow label="scope" refs={entity.scope} />
        <RefChipRow label="governs" refs={entity.governs} />
        <RefChipRow label="assumes" refs={entity.assumes} />
        <RefChipRow label="implements" refs={entity.implements} />
      </div>
      <RulesPreview entity={entity} />
      <BindingPreview bindings={props.bindings} />
      {props.isCliEngine && boundFiles.length > 0 && (
        <FileContractSection repoPath={props.repoPath} files={boundFiles} />
      )}
    </div>
  );
}

function EntityDetailModal(props: {
  entity: AelEntity;
  bindings: AelCodeBinding[];
  components: ComponentNode[];
  repoPath: string | undefined;
  isCliEngine: boolean;
  onClose: () => void;
}) {
  const meta = CATEGORY_META[KIND_CATEGORY[props.entity.kind]];
  const onCloseRef = useRef(props.onClose);
  onCloseRef.current = props.onClose;

  useMountEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCloseRef.current();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-6 backdrop-blur-xs" onClick={props.onClose}>
      <div
        style={{ borderColor: meta.border }}
        className="flex max-h-[84vh] w-full max-w-2xl flex-col overflow-hidden rounded-lg border bg-[#131312] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-start justify-between gap-3 border-b border-[#252522] bg-[#161614] px-5 py-3.5">
          <div>
            <div className="flex items-center gap-2">
              <span style={{ color: meta.color, backgroundColor: meta.tint }} className="rounded px-2 py-0.5 font-mono text-[11px] font-medium">
                {KIND_DISPLAY[props.entity.kind]}
              </span>
              <span className="font-mono text-[11px] text-[#6f6b64]">{props.entity.id}</span>
            </div>
            <h3 className="mt-1.5 font-mono text-sm font-semibold text-[#ece8e0]">{props.entity.title || props.entity.id}</h3>
          </div>
          <button type="button" onClick={props.onClose} className="rounded p-1 text-[#8d887f] hover:bg-[#232320] hover:text-[#ece8e0]">
            <X className="h-4 w-4" />
          </button>
        </div>
        <EntityDetailBody
          entity={props.entity}
          bindings={props.bindings}
          components={props.components}
          repoPath={props.repoPath}
          isCliEngine={props.isCliEngine}
        />
      </div>
    </div>
  );
}

function formatDiagnosticLocation(diag: AelDiagnostic): string | null {
  if (diag.path) {
    return diag.line != null ? `${diag.path}:${diag.line}` : diag.path;
  }
  return diag.entity_id;
}

function DiagnosticRow(props: { diag: AelDiagnostic }) {
  const { diag } = props;
  const location = formatDiagnosticLocation(diag);
  const toneCls =
    diag.severity === "error"
      ? "border-[#4b2323] bg-[#211212] text-[#fca5a5]"
      : "border-[#4a3b1c] bg-[#1f1a10] text-[#f3d186]";
  return (
    <div className={`space-y-1.5 rounded border px-3 py-2 text-xs ${toneCls}`}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className="rounded bg-black/30 px-1.5 py-0.5 font-mono text-[10px] uppercase">{diag.severity}</span>
          <span className="font-mono text-[11px] font-medium">{DIAGNOSTIC_LABELS[diag.kind]}</span>
          {diag.rule && (
            <span className="rounded border border-white/10 bg-black/40 px-1.5 py-0.5 font-mono text-[10px] text-[#ece8e0]">
              {diag.rule}
            </span>
          )}
          <span className="text-[#d6d2c9]">{diag.message}</span>
        </div>
        {location && <span className="font-mono text-[10px] text-[#9c968c]">{location}</span>}
      </div>
      {diag.fix_in_code && (
        <div className="rounded border border-[#1f3b2a] bg-[#0f1914] px-2.5 py-1 font-mono text-[11px] text-[#9ee0b3]">
          <span className="text-[#4cc9a0]">fix:</span> {diag.fix_in_code}
        </div>
      )}
      {diag.escalate_hint && (
        <div className="rounded border border-[#574623] bg-[#1b170e] px-2.5 py-1 font-mono text-[11px] text-[#f3d186]">
          <span className="text-[#d9a83a]">escalate:</span> {diag.escalate_hint}
        </div>
      )}
    </div>
  );
}

function DiagnosticsAndSourcePanel(props: { ael: AelAuditSummary }) {
  const [sourceOpen, setSourceOpen] = useState(false);
  const specFileCount = props.ael.spec_files?.length ?? 0;
  return (
    <div className="space-y-4 border-t border-[#252522] bg-[#111110] px-4 py-4">
      <div>
        <div className="mb-2 flex items-center justify-between">
          <span className="font-mono text-[11px] font-semibold uppercase tracking-wider text-[#9c968c]">
            Audit Findings ({props.ael.diagnostics.length})
          </span>
          {props.ael.unowned_files.length > 0 && (
            <span className="font-mono text-[10px] text-[#d9a83a]">{props.ael.unowned_files.length} unowned files</span>
          )}
        </div>
        {props.ael.diagnostics.length === 0 ? (
          <div className="rounded border border-[#1f3b2a] bg-[#101c15] px-3 py-2 text-xs text-[#7dc991]">
            All ownership globs, typed references, and invariants check out cleanly.
          </div>
        ) : (
          <div className="space-y-1.5">
            {props.ael.diagnostics.map((diag, idx) => (
              <DiagnosticRow key={`${diag.kind}-${diag.rule ?? ""}-${diag.entity_id ?? diag.path ?? idx}`} diag={diag} />
            ))}
          </div>
        )}
      </div>

      <div className="rounded border border-[#272724] bg-[#141413]">
        <button
          type="button"
          onClick={() => setSourceOpen((v) => !v)}
          className="flex w-full items-center justify-between px-3 py-2 text-left font-mono text-xs text-[#c7c2b8] hover:text-[#ece8e0]"
        >
          <span className="flex items-center gap-1.5">
            {sourceOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
            <FileCode2 className="h-3.5 w-3.5 text-[#8d887f]" />
            Raw {props.ael.spec_path}
            {specFileCount > 0 && (
              <span className="rounded border border-[#2c2b28] bg-[#1b1b18] px-1.5 py-0.5 text-[10px] text-[#9c968c]">
                {specFileCount} {specFileCount === 1 ? "file" : "files"}
              </span>
            )}
          </span>
          <span className="text-[10px] text-[#6f6b64]">{props.ael.raw_source.length} chars</span>
        </button>
        {sourceOpen && (
          <pre className="max-h-80 overflow-auto border-t border-[#252522] bg-[#0e0e0d] p-3 font-mono text-[11px] leading-relaxed text-[#d6d2c9]">
            {props.ael.raw_source || "No AEL specification written yet. Use the header action to initialize or draft one."}
          </pre>
        )}
      </div>
    </div>
  );
}

function EntityGrid(props: { entities: AelEntity[]; bindings: Map<string, AelCodeBinding[]>; onInspect: (entity: AelEntity) => void }) {
  if (props.entities.length === 0) {
    return <div className="px-4 py-8 text-center font-mono text-xs text-[#6f6b64]">No AEL entities match the active filter.</div>;
  }
  return (
    <div className="grid grid-cols-1 gap-3 p-4 md:grid-cols-2 xl:grid-cols-3">
      {props.entities.map((entity) => (
        <AelEntityCard
          key={`${entity.kind}:${entity.id}`}
          entity={entity}
          bindings={props.bindings.get(entity.id) ?? []}
          onInspect={() => props.onInspect(entity)}
        />
      ))}
    </div>
  );
}

function indexBindings(bindings: AelCodeBinding[]) {
  const map = new Map<string, AelCodeBinding[]>();
  for (const binding of bindings) {
    const list = map.get(binding.target.id) ?? [];
    list.push(binding);
    map.set(binding.target.id, list);
  }
  return map;
}

function filterAndCountEntities(entities: AelEntity[], category: VisualCategory | "all", query: string) {
  const counts: Record<VisualCategory, number> = { intent: 0, architecture: 0, behavior: 0, reasoning: 0 };
  const needle = query.trim().toLowerCase();
  const filtered: AelEntity[] = [];
  for (const entity of entities) {
    const cat = KIND_CATEGORY[entity.kind];
    counts[cat] += 1;
    const matchesCat = category === "all" || cat === category;
    const matchesQuery =
      !needle ||
      entity.id.toLowerCase().includes(needle) ||
      entity.title.toLowerCase().includes(needle) ||
      entity.statement.toLowerCase().includes(needle);
    if (matchesCat && matchesQuery) filtered.push(entity);
  }
  return { counts, filtered };
}

export function AelSpecView(props: AelSpecViewProps) {
  const [category, setCategory] = useState<VisualCategory | "all">("all");
  const [selectedEntity, setSelectedEntity] = useState<AelEntity | null>(null);
  const [actionState, setActionState] = useState<AelActionState>({ status: "idle" });
  const ael = props.snapshot.ael ?? null;
  const bindingsByTarget = useMemo(() => indexBindings(ael?.bindings ?? []), [ael?.bindings]);
  const summary = useMemo(
    () => filterAndCountEntities(ael?.entities ?? [], category, props.searchQuery ?? ""),
    [ael?.entities, category, props.searchQuery],
  );

  const runAction = async (action: AelActionKind, work: () => Promise<WorkbenchSnapshot>) => {
    setActionState({ status: "running", action });
    try {
      props.onSnapshotUpdate(await work());
      if (action === "draft") setSelectedEntity(null);
      setActionState({ status: "idle" });
    } catch (err: unknown) {
      setActionState({
        status: "error",
        action,
        message: err instanceof Error ? err.message : String(err),
      });
    }
  };

  const runningAction = actionState.status === "running" ? actionState.action : null;

  if (!ael) {
    return (
      <div className="flex h-full flex-1 flex-col items-center justify-center gap-3 bg-[#0e0e0d] p-8 text-xs text-[#8d887f]">
        <p>No AEL specification audit is available for this snapshot yet.</p>
        <button
          type="button"
          disabled={runningAction !== null}
          onClick={() => void runAction("draft", () => draftAelSpec(props.repoPath))}
          className="flex items-center gap-1.5 rounded border border-[#3a3834] bg-[#ece8e0] px-3 py-1.5 text-xs font-medium text-[#111110] hover:bg-white disabled:opacity-50"
        >
          <Sparkles className="h-3.5 w-3.5" />
          Draft spec from Scan
        </button>
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col bg-[#0e0e0d]">
      <AelHeaderStrip
        ael={ael}
        runningAction={runningAction}
        onDraft={() => void runAction("draft", () => draftAelSpec(props.repoPath))}
        onCheck={(acceptSpecChanges) =>
          void runAction(acceptSpecChanges ? "accept" : "check", () =>
            runAelCheck(props.repoPath, acceptSpecChanges),
          )
        }
        onLock={() => void runAction("lock", () => runAelLock(props.repoPath))}
      />
      <CategoryFilterBar selected={category} counts={summary.counts} total={ael.entities.length} onSelect={setCategory} />
      {actionState.status === "error" && (
        <div className="border-b border-[#4b2323] bg-[#211212] px-4 py-2 text-xs text-[#f87171]">
          AEL {actionState.action} failed: {actionState.message}
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto">
        <EntityGrid entities={summary.filtered} bindings={bindingsByTarget} onInspect={setSelectedEntity} />
        <DiagnosticsAndSourcePanel ael={ael} />
      </div>
      {selectedEntity && (
        <EntityDetailModal
          entity={selectedEntity}
          bindings={bindingsByTarget.get(selectedEntity.id) ?? []}
          components={props.snapshot.components}
          repoPath={props.repoPath}
          isCliEngine={ael.engine === "ael-cli"}
          onClose={() => setSelectedEntity(null)}
        />
      )}
    </div>
  );
}
