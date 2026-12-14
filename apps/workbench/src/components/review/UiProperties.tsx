import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  FileCode2,
  FlaskConical,
  HelpCircle,
  Loader2,
  XCircle,
} from "lucide-react";
import { isTauriRuntime } from "../../api/tauri";

export type UiPropertiesProfile = "openmouth" | "generic";
export type UiPropertyRunStatus = "passed" | "violated" | "inconclusive" | "error";
export type UiPropertyStatus = "passed" | "violated" | "inconclusive";

export interface UiPropertyEntry {
  name: string;
  status: UiPropertyStatus;
  detail: string;
}

export interface UiPropertiesReport {
  version: 1;
  engine: "bombadil";
  profile: UiPropertiesProfile;
  scope: "working-copy";
  status: UiPropertyRunStatus;
  actions: number;
  properties: UiPropertyEntry[];
  trace: string | null;
  notes: string[];
}

export interface UiPropertiesSummary {
  total: number;
  passed: number;
  violated: number;
  inconclusive: number;
}

const VALID_RUN_STATUSES: ReadonlySet<string> = new Set([
  "passed",
  "violated",
  "inconclusive",
  "error",
]);

const VALID_PROPERTY_STATUSES: ReadonlySet<string> = new Set([
  "passed",
  "violated",
  "inconclusive",
]);

const RUN_STATUS_STYLES: Record<UiPropertyRunStatus, { badge: string; label: string }> = {
  passed: {
    badge: "border-[#2c4f37] bg-[#14261a] text-[#7dc991]",
    label: "Passed",
  },
  violated: {
    badge: "border-[#5c2c2c] bg-[#261414] text-[#f09292]",
    label: "Violated",
  },
  inconclusive: {
    badge: "border-[#544320] bg-[#241d10] text-[#e8b86d]",
    label: "Inconclusive",
  },
  error: {
    badge: "border-[#5c2c2c] bg-[#261414] text-[#f09292]",
    label: "Error",
  },
};

const PROPERTY_STATUS_STYLES: Record<UiPropertyStatus, string> = {
  passed: "border-[#2c4f37] bg-[#14261a] text-[#7dc991]",
  violated: "border-[#5c2c2c] bg-[#261414] text-[#f09292]",
  inconclusive: "border-[#544320] bg-[#241d10] text-[#e8b86d]",
};

const PROFILE_EXPLANATIONS: Record<UiPropertiesProfile, string> = {
  openmouth: [
    "Drives the synthetic OpenMouth clinic UI with randomized browser actions (~30s)",
    "against isolated /api fixtures and checks that UI invariants hold throughout",
    "interactive workflows.",
  ].join(" "),
  generic: [
    "Drives rendered React routes in an isolated browser with randomized actions (~30s)",
    "and checks general browser stability and navigation invariants without contacting",
    "live services.",
  ].join(" "),
};

const ENTRY_CARD_CLASS = [
  "flex flex-col gap-1 rounded-md border border-[#242a35]",
  "bg-[#0f1217] px-3 py-2.5 text-xs",
].join(" ");

const TRACE_BAR_CLASS = [
  "flex flex-wrap items-center justify-between gap-2 rounded-md",
  "border border-[#242a35] bg-[#0f1217] px-3 py-2 text-[11px]",
].join(" ");

const PROFILE_MISMATCH_CLASS = [
  "flex items-center gap-2 rounded border border-[#4a3e22]",
  "bg-[#1f1a10] px-3 py-1.5 text-[11px] text-[#e8b86d]",
].join(" ");

const PROFILE_BADGE_CLASS = [
  "rounded border border-[#2d3d56] bg-[#152033]",
  "px-2 py-0.5 text-[11px] text-[#a7c6f7]",
].join(" ");

const SEPARATE_BADGE_CLASS = [
  "rounded border border-[#2d2c28] bg-[#171715]",
  "px-2 py-0.5 text-[11px] text-[#aca79d]",
].join(" ");

const BUSY_BANNER_CLASS = [
  "flex items-center gap-3 rounded-md border border-[#344d73]",
  "bg-[#121c2c] px-3.5 py-2.5 text-xs text-[#c7dcff]",
].join(" ");

const ERROR_BANNER_CLASS = [
  "flex items-start gap-2 rounded-md border border-[#5c2c2c]",
  "bg-[#241313] px-3.5 py-2.5 text-xs text-[#f09292]",
].join(" ");

const IDLE_BOX_CLASS = [
  "rounded-md border border-dashed border-[#2b3444]",
  "bg-[#0f1217] px-4 py-3 text-xs text-[#9aa4b5]",
].join(" ");

const PROFILE_LABELS: Record<UiPropertiesProfile, string> = {
  openmouth: "OpenMouth",
  generic: "Generic",
};

interface TruthfulnessInput {
  actions: number;
  properties: UiPropertyEntry[];
  trace: string | null;
}

const RUN_STATUS_VALIDATORS: Record<UiPropertyRunStatus, (input: TruthfulnessInput) => boolean> = {
  passed: ({ actions, properties, trace }) =>
    actions > 0 &&
    properties.length > 0 &&
    trace !== null &&
    properties.every((entry) => entry.status === "passed"),
  violated: () => true,
  inconclusive: ({ properties }) => !properties.some((entry) => entry.status === "violated"),
  error: () => true,
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isSafeAbsoluteTracePath(value: unknown): value is string {
  if (typeof value !== "string" || value.includes("..")) {
    return false;
  }
  const isAbsolute = value.startsWith("/") || /^[A-Za-z]:[/\\]/.test(value);
  if (!isAbsolute) {
    return false;
  }
  const segments = value.split(/[/\\]/);
  return segments[segments.length - 1] === "trace.bombadil";
}

function parseOptionalTrace(raw: unknown): { ok: true; value: string | null } | { ok: false } {
  if (raw === null) {
    return { ok: true, value: null };
  }
  if (isSafeAbsoluteTracePath(raw)) {
    return { ok: true, value: raw };
  }
  return { ok: false };
}

function parsePropertiesHeader(raw: Record<string, unknown>): {
  profile: UiPropertiesProfile;
  status: UiPropertyRunStatus;
  actions: number;
} | null {
  if (raw.version !== 1 || raw.engine !== "bombadil" || raw.scope !== "working-copy") {
    return null;
  }
  if (raw.profile !== "openmouth" && raw.profile !== "generic") {
    return null;
  }
  if (typeof raw.status !== "string" || !VALID_RUN_STATUSES.has(raw.status)) {
    return null;
  }
  if (typeof raw.actions !== "number" || !Number.isSafeInteger(raw.actions) || raw.actions < 0) {
    return null;
  }
  return {
    profile: raw.profile,
    status: raw.status as UiPropertyRunStatus,
    actions: raw.actions,
  };
}

function parsePropertyEntry(raw: unknown): UiPropertyEntry | null {
  if (!isRecord(raw) || typeof raw.name !== "string" || raw.name.trim().length === 0) {
    return null;
  }
  if (typeof raw.status !== "string" || !VALID_PROPERTY_STATUSES.has(raw.status)) {
    return null;
  }
  if (typeof raw.detail !== "string") {
    return null;
  }
  return {
    name: raw.name,
    status: raw.status as UiPropertyStatus,
    detail: raw.detail,
  };
}

function parsePropertyList(rawList: unknown): UiPropertyEntry[] | null {
  if (!Array.isArray(rawList)) {
    return null;
  }
  const entries: UiPropertyEntry[] = [];
  for (const item of rawList) {
    const parsed = parsePropertyEntry(item);
    if (!parsed) {
      return null;
    }
    entries.push(parsed);
  }
  return entries;
}

function parseNotesList(rawNotes: unknown): string[] | null {
  if (!Array.isArray(rawNotes)) {
    return null;
  }
  const notes: string[] = [];
  for (const item of rawNotes) {
    if (typeof item !== "string") {
      return null;
    }
    if (item.trim().length > 0) {
      notes.push(item);
    }
  }
  return notes;
}

export function normalizeUiPropertiesReport(raw: unknown): UiPropertiesReport | null {
  if (!isRecord(raw)) {
    return null;
  }
  const header = parsePropertiesHeader(raw);
  const traceResult = parseOptionalTrace(raw.trace);
  const properties = parsePropertyList(raw.properties);
  const notes = parseNotesList(raw.notes);
  if (!header || !traceResult.ok || !properties || !notes) {
    return null;
  }
  const truthful = RUN_STATUS_VALIDATORS[header.status]({
    actions: header.actions,
    properties,
    trace: traceResult.value,
  });
  if (!truthful) {
    return null;
  }

  return {
    version: 1,
    engine: "bombadil",
    profile: header.profile,
    scope: "working-copy",
    status: header.status,
    actions: header.actions,
    properties,
    trace: traceResult.value,
    notes,
  };
}

export function summarizeUiProperties(report: UiPropertiesReport): UiPropertiesSummary {
  const counts = { passed: 0, violated: 0, inconclusive: 0 };
  for (const entry of report.properties) {
    counts[entry.status] += 1;
  }
  return {
    total: report.properties.length,
    passed: counts.passed,
    violated: counts.violated,
    inconclusive: counts.inconclusive,
  };
}

export async function invokeRunUiProperties(
  repoPath: string | undefined,
  profile: UiPropertiesProfile,
): Promise<UiPropertiesReport> {
  if (!isTauriRuntime()) {
    throw new Error("UI property tests are only available in the desktop app.");
  }
  const raw = await invoke<unknown>("run_ui_properties", {
    repoPath: repoPath ?? null,
    profile,
  });
  const parsed = normalizeUiPropertiesReport(raw);
  if (!parsed) {
    throw new Error("Desktop runner returned an invalid Bombadil property test payload.");
  }
  return parsed;
}

const PROPERTY_STATUS_ICONS: Record<UiPropertyStatus, () => ReactNode> = {
  passed: () => <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[#7dc991]" />,
  violated: () => <XCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[#f09292]" />,
  inconclusive: () => <HelpCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[#e8b86d]" />,
};

function PropertyMetricCard(props: { label: string; value: number; tone: string }) {
  return (
    <div className="rounded-md border border-[#242a35] bg-[#101319] px-3 py-2">
      <div className="text-[11px] text-[#95a1b3]">{props.label}</div>
      <div className={`mt-0.5 font-mono text-base font-semibold ${props.tone}`}>{props.value}</div>
    </div>
  );
}

function PropertyEntriesList(props: { entries: UiPropertyEntry[] }) {
  if (props.entries.length === 0) {
    return (
      <p className="rounded border border-[#242a35] bg-[#0f1217] px-3 py-2 text-xs text-[#9aa4b5]">
        No individual property evaluations were recorded in this run.
      </p>
    );
  }

  return (
    <ul className="space-y-2">
      {props.entries.map((entry, idx) => {
        const badgeStyle = PROPERTY_STATUS_STYLES[entry.status];
        return (
          <li key={`${idx}:${entry.name}`} className={ENTRY_CARD_CLASS}>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex min-w-0 items-start gap-2">
                {PROPERTY_STATUS_ICONS[entry.status]()}
                <span className="break-all font-mono font-medium text-[#eef2fa]">
                  {entry.name}
                </span>
              </div>
              <span
                className={`rounded border px-2 py-0.5 text-[10px] font-medium uppercase ${badgeStyle}`}
              >
                {entry.status}
              </span>
            </div>
            <p className="pl-5 text-xs leading-relaxed text-[#b2bccb]">
              {entry.detail || "No additional detail recorded."}
            </p>
          </li>
        );
      })}
    </ul>
  );
}

function PropertyNotesList(props: { notes: string[] }) {
  if (props.notes.length === 0) {
    return null;
  }

  return (
    <div className="rounded-md border border-[#242a35] bg-[#0f1217] px-3 py-2.5 text-xs">
      <div className="font-medium text-[#c5cfe0]">Run notes</div>
      <ul className="mt-1.5 space-y-1 text-[#9faab9]">
        {props.notes.map((note, idx) => (
          <li key={`${idx}:${note}`} className="flex items-start gap-2 leading-relaxed">
            <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-[#8cb4f5]" />
            <span className="min-w-0 break-words">{note}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function PropertiesReportBody(props: {
  report: UiPropertiesReport;
  selectedProfile: UiPropertiesProfile;
}) {
  const summary = summarizeUiProperties(props.report);

  return (
    <div className="flex flex-col gap-3">
      <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-5">
        <PropertyMetricCard
          label="Browser actions"
          value={props.report.actions}
          tone="text-[#a7c6f7]"
        />
        <PropertyMetricCard label="Properties" value={summary.total} tone="text-[#eef2fa]" />
        <PropertyMetricCard label="Passed" value={summary.passed} tone="text-[#7dc991]" />
        <PropertyMetricCard label="Violated" value={summary.violated} tone="text-[#f09292]" />
        <PropertyMetricCard
          label="Inconclusive"
          value={summary.inconclusive}
          tone="text-[#e8b86d]"
        />
      </div>

      <div className={TRACE_BAR_CLASS}>
        <span className="inline-flex items-center gap-1.5 font-medium text-[#b5c0d1]">
          <FileCode2 className="h-3.5 w-3.5 text-[#8cb4f5]" />
          Recorded trace
        </span>
        {props.report.trace ? (
          <code className="min-w-0 break-all font-mono text-[#d8e3f5]">{props.report.trace}</code>
        ) : (
          <span className="text-[#8a94a6]">No trace file recorded for this run</span>
        )}
      </div>

      {props.report.profile !== props.selectedProfile && (
        <div className={PROFILE_MISMATCH_CLASS}>
          <Activity className="h-3.5 w-3.5 shrink-0" />
          <span>
            Showing results from the <strong>{props.report.profile}</strong> profile (current
            selector: <strong>{props.selectedProfile}</strong>).
          </span>
        </div>
      )}

      <PropertyEntriesList entries={props.report.properties} />
      <PropertyNotesList notes={props.report.notes} />
    </div>
  );
}

export interface UiPropertiesSectionProps {
  profile: UiPropertiesProfile;
  report: UiPropertiesReport | null;
  running: boolean;
  elapsedSeconds: number;
  error: string | null;
}

function PropertiesSectionHeader(props: {
  profile: UiPropertiesProfile;
  status: UiPropertyRunStatus | null;
}) {
  const statusStyle = props.status ? RUN_STATUS_STYLES[props.status] : null;

  return (
    <div className="flex flex-wrap items-start justify-between gap-2">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <FlaskConical className="h-4 w-4 text-[#8cb4f5]" />
          <h3 className="text-sm font-semibold text-[#eef2fa]">
            Browser Property Tests (Bombadil)
          </h3>
          <span className={PROFILE_BADGE_CLASS}>
            Profile: {PROFILE_LABELS[props.profile]}
          </span>
          <span className={SEPARATE_BADGE_CLASS}>
            Separate from Flashwright captures
          </span>
        </div>
        <p className="mt-1.5 text-xs leading-relaxed text-[#a8b3c4]">
          {PROFILE_EXPLANATIONS[props.profile]}
        </p>
      </div>

      {statusStyle && (
        <span
          className={`shrink-0 rounded border px-2.5 py-1 text-xs font-medium ${statusStyle.badge}`}
        >
          {statusStyle.label}
        </span>
      )}
    </div>
  );
}

export function UiPropertiesSection(props: UiPropertiesSectionProps) {
  const showIdleNotice = !props.report && !props.running && !props.error;

  return (
    <section
      aria-label="Bombadil browser property tests"
      className="flex flex-col gap-3 rounded-lg border border-[#273142] bg-[#12151b] p-4"
    >
      <PropertiesSectionHeader profile={props.profile} status={props.report?.status ?? null} />

      {props.running && (
        <div className={BUSY_BANNER_CLASS}>
          <Loader2 className="h-4 w-4 shrink-0 animate-spin" />
          <div>
            <p className="font-medium">
              Running property tests with Bombadil ({props.profile} profile) ·{" "}
              {props.elapsedSeconds}s elapsed
            </p>
            <p className="mt-0.5 text-[11px] text-[#95b1de]">
              Executing randomized browser actions in an isolated sandbox without inherited secrets.
              Existing Flashwright captures stay untouched while overlapping runs are blocked.
            </p>
          </div>
        </div>
      )}

      {props.error && (
        <div className={ERROR_BANNER_CLASS}>
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="min-w-0 break-words">{props.error}</span>
        </div>
      )}

      {showIdleNotice && (
        <div className={IDLE_BOX_CLASS}>
          No property test run recorded in this session yet. Click{" "}
          <strong className="text-[#dce7fa]">Run property tests</strong> above to test behavioral
          invariants on the local working copy without modifying Flashwright captures.
        </div>
      )}

      {props.report && (
        <PropertiesReportBody report={props.report} selectedProfile={props.profile} />
      )}
    </section>
  );
}
