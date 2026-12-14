import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  AlertTriangle,
  Camera,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Clock,
  FlaskConical,
  FolderGit2,
  History,
  Layers,
  Loader2,
  Maximize2,
  Play,
  Search,
  ShieldCheck,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { isTauriRuntime } from "../../api/tauri";
import { useAssetUrl } from "../../hooks/useAssetUrl";
import {
  invokeRunUiProperties,
  normalizeUiPropertiesReport,
  summarizeUiProperties,
  UiPropertiesSection,
  type UiPropertiesReport,
  type UiPropertiesSummary,
  type UiPropertyEntry,
  type UiPropertyRunStatus,
  type UiPropertyStatus,
} from "./UiProperties";

export {
  invokeRunUiProperties,
  normalizeUiPropertiesReport,
  summarizeUiProperties,
  UiPropertiesSection,
};
export type {
  UiPropertiesReport,
  UiPropertiesSummary,
  UiPropertyEntry,
  UiPropertyRunStatus,
  UiPropertyStatus,
};

export type UiCoverageProfile = "openmouth" | "generic";
export type UiCoverageRouteStatus = "captured" | "redirected" | "failed" | "skipped";
export type UiCoverageStatusFilter = "all" | UiCoverageRouteStatus;

export interface UiCoverageState {
  name: string;
  image: string;
}

export interface UiCoverageRoute {
  path: string;
  source: string;
  status: UiCoverageRouteStatus;
  reason: string;
  states: UiCoverageState[];
}

export interface UiCoverageReport {
  version: number;
  engine: "flashwright";
  profile: UiCoverageProfile;
  scope: "working-copy";
  startedAt: string;
  routes: UiCoverageRoute[];
  gaps: string[];
  repoPath: string;
  repoName: string;
  repoIdentity: string;
  sourceFingerprint: string;
  currentSourceFingerprint: string;
  workingCopyChanged: boolean;
}

export interface UiCoverageSummary {
  totalRoutes: number;
  captured: number;
  redirected: number;
  failed: number;
  skipped: number;
  totalScreenshots: number;
  totalGaps: number;
}

export interface LightboxShot {
  id: string;
  routePath: string;
  routeSource: string;
  status: UiCoverageRouteStatus;
  reason: string;
  stateName: string;
  image: string;
}

const MIN_GALLERY_ZOOM = 50;
const MAX_GALLERY_ZOOM = 300;
const ZOOM_STEP = 25;

const VALID_STATUSES: ReadonlySet<string> = new Set([
  "captured",
  "redirected",
  "failed",
  "skipped",
]);

const STATUS_FILTERS: ReadonlyArray<UiCoverageStatusFilter> = [
  "all",
  "captured",
  "redirected",
  "failed",
  "skipped",
];

const STATUS_BADGE_STYLES: Record<UiCoverageRouteStatus, string> = {
  captured: "border-[#2c4f37] bg-[#14261a] text-[#7dc991]",
  redirected: "border-[#544320] bg-[#241d10] text-[#e8b86d]",
  failed: "border-[#5c2c2c] bg-[#261414] text-[#f09292]",
  skipped: "border-[#33322e] bg-[#1a1a18] text-[#a5a096]",
};

const RUN_PROPERTIES_BTN_CLASS = [
  "inline-flex items-center gap-1.5 rounded-md border border-[#455c82]",
  "bg-[#162133] px-3 py-1.5 text-xs font-medium text-[#c7dcff]",
  "transition-colors hover:bg-[#1e2d45] disabled:cursor-not-allowed disabled:opacity-50",
].join(" ");

const PROFILE_OPTIONS: ReadonlyArray<{
  id: UiCoverageProfile;
  label: string;
  hint: string;
}> = [
  { id: "openmouth", label: "OpenMouth", hint: "Synthetic clinic fixture API" },
  { id: "generic", label: "Generic", hint: "Vite React Router exploration" },
];

function useMountEffect(effect: () => void | (() => void)) {
  const effectRef = useRef(effect);
  effectRef.current = effect;
  useEffect(() => effectRef.current(), []);
}

export function clampGalleryZoom(percent: number): number {
  if (!Number.isFinite(percent)) {
    return 100;
  }
  return Math.min(MAX_GALLERY_ZOOM, Math.max(MIN_GALLERY_ZOOM, Math.round(percent)));
}

export function stepGalleryZoom(current: number, direction: "in" | "out"): number {
  const delta = direction === "in" ? ZOOM_STEP : -ZOOM_STEP;
  return clampGalleryZoom(current + delta);
}

export function summarizeUiCoverage(report: UiCoverageReport): UiCoverageSummary {
  const counts = { captured: 0, redirected: 0, failed: 0, skipped: 0 };
  let totalScreenshots = 0;

  for (const route of report.routes) {
    counts[route.status] += 1;
    totalScreenshots += route.states.length;
  }

  return {
    totalRoutes: report.routes.length,
    captured: counts.captured,
    redirected: counts.redirected,
    failed: counts.failed,
    skipped: counts.skipped,
    totalScreenshots,
    totalGaps: report.gaps.length,
  };
}

export function filterCoverageRoutes(
  routes: UiCoverageRoute[],
  statusFilter: UiCoverageStatusFilter,
  query: string,
): UiCoverageRoute[] {
  const needle = query.trim().toLowerCase();
  return routes.filter((route) => {
    if (statusFilter !== "all" && route.status !== statusFilter) {
      return false;
    }
    if (!needle) {
      return true;
    }
    const textMatch =
      route.path.toLowerCase().includes(needle) ||
      route.source.toLowerCase().includes(needle) ||
      route.reason.toLowerCase().includes(needle);
    return textMatch || route.states.some((item) => item.name.toLowerCase().includes(needle));
  });
}

export function flattenCoverageScreenshots(routes: UiCoverageRoute[]): LightboxShot[] {
  const shots: LightboxShot[] = [];
  routes.forEach((route, routeIdx) => {
    route.states.forEach((stateItem, stateIdx) => {
      shots.push({
        id: `${routeIdx}:${stateIdx}:${route.path}:${stateItem.name}`,
        routePath: route.path,
        routeSource: route.source,
        status: route.status,
        reason: route.reason,
        stateName: stateItem.name,
        image: stateItem.image,
      });
    });
  });
  return shots;
}

function isSafeAbsolutePngPath(value: unknown): value is string {
  if (typeof value !== "string" || value.length < 6) {
    return false;
  }
  if (!value.endsWith(".png") || value.includes("..")) {
    return false;
  }
  return value.startsWith("/") || /^[A-Za-z]:[\\/]/.test(value);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function readOptionalString(record: Record<string, unknown>, key: string): string {
  const value = record[key];
  return typeof value === "string" ? value : "";
}

function parseRouteState(raw: unknown): UiCoverageState | null {
  if (!isRecord(raw) || typeof raw.name !== "string" || raw.name.trim().length === 0) {
    return null;
  }
  if (!isSafeAbsolutePngPath(raw.image)) {
    return null;
  }
  return { name: raw.name, image: raw.image };
}

function parseCoverageRoute(raw: unknown): UiCoverageRoute | null {
  if (!isRecord(raw) || typeof raw.path !== "string" || raw.path.trim().length === 0) {
    return null;
  }
  if (typeof raw.source !== "string" || typeof raw.status !== "string" || !VALID_STATUSES.has(raw.status)) {
    return null;
  }
  if (!Array.isArray(raw.states)) {
    return null;
  }
  const states: UiCoverageState[] = [];
  for (const item of raw.states) {
    const parsed = parseRouteState(item);
    if (!parsed) {
      return null;
    }
    states.push(parsed);
  }
  return {
    path: raw.path,
    source: raw.source,
    status: raw.status as UiCoverageRouteStatus,
    reason: readOptionalString(raw, "reason"),
    states,
  };
}

function parseRoutesList(rawRoutes: unknown): UiCoverageRoute[] | null {
  if (!Array.isArray(rawRoutes)) {
    return null;
  }
  const routes: UiCoverageRoute[] = [];
  for (const routeRaw of rawRoutes) {
    const parsed = parseCoverageRoute(routeRaw);
    if (!parsed) {
      return null;
    }
    routes.push(parsed);
  }
  return routes;
}

export function normalizeUiCoverageReport(raw: unknown): UiCoverageReport | null {
  if (!isRecord(raw) || raw.version !== 1 || raw.engine !== "flashwright" || raw.scope !== "working-copy") {
    return null;
  }
  if (raw.profile !== "openmouth" && raw.profile !== "generic") {
    return null;
  }
  if (typeof raw.startedAt !== "string" || raw.startedAt.trim().length === 0 || !Array.isArray(raw.gaps)) {
    return null;
  }
  const routes = parseRoutesList(raw.routes);
  if (!routes) {
    return null;
  }
  const gaps = raw.gaps.filter((gap): gap is string => typeof gap === "string" && gap.trim().length > 0);

  return {
    version: 1,
    engine: "flashwright",
    profile: raw.profile,
    scope: "working-copy",
    startedAt: raw.startedAt,
    routes,
    gaps,
    repoPath: readOptionalString(raw, "repoPath"),
    repoName: readOptionalString(raw, "repoName"),
    repoIdentity: readOptionalString(raw, "repoIdentity"),
    sourceFingerprint: readOptionalString(raw, "sourceFingerprint"),
    currentSourceFingerprint: readOptionalString(raw, "currentSourceFingerprint"),
    workingCopyChanged: Boolean(raw.workingCopyChanged),
  };
}

async function invokeRunUiCoverage(
  repoPath: string | undefined,
  profile: UiCoverageProfile,
): Promise<UiCoverageReport> {
  if (!isTauriRuntime()) {
    throw new Error("UI coverage exploration is only available in the desktop app.");
  }
  const raw = await invoke<unknown>("run_ui_coverage", {
    repoPath: repoPath ?? null,
    profile,
  });
  const parsed = normalizeUiCoverageReport(raw);
  if (!parsed) {
    throw new Error("Desktop runner returned an invalid UI coverage report payload.");
  }
  return parsed;
}

async function invokeLatestUiCoverage(
  repoPath: string | undefined,
): Promise<UiCoverageReport | null> {
  if (!isTauriRuntime()) {
    return null;
  }
  const raw = await invoke<unknown>("latest_ui_coverage", {
    repoPath: repoPath ?? null,
  });
  if (raw === null || raw === undefined) {
    return null;
  }
  const parsed = normalizeUiCoverageReport(raw);
  if (!parsed) {
    throw new Error("Stored UI coverage report failed validation.");
  }
  return parsed;
}

function repoBasename(repoPath: string | undefined): string {
  if (!repoPath) {
    return "Current repository";
  }
  const trimmed = repoPath.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

export interface UiCoverageToolbarProps {
  mode: "diff" | "screens";
  repoPath: string | undefined;
  onModeChange: (next: "diff" | "screens") => void;
}

export function UiCoverageToolbar(props: UiCoverageToolbarProps) {
  if (!isTauriRuntime()) {
    return null;
  }

  return (
    <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242421] bg-[#111110] px-3 py-1.5 text-xs">
      <div className="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          onClick={() => props.onModeChange("diff")}
          className={`inline-flex items-center gap-1.5 rounded border px-2.5 py-1 text-xs font-medium transition-colors ${
            props.mode === "diff"
              ? "border-[#4b473f] bg-[#22211e] text-[#f3efe6]"
              : "border-[#272724] bg-[#151513] text-[#a39e94] hover:border-[#3e3c37] hover:text-[#ece8e0]"
          }`}
        >
          <Layers className="h-3.5 w-3.5" />
          Diff Stories
        </button>
        <button
          type="button"
          onClick={() => props.onModeChange("screens")}
          className={`inline-flex items-center gap-1.5 rounded border px-2.5 py-1 text-xs font-medium transition-colors ${
            props.mode === "screens"
              ? "border-[#5d7a64] bg-[#16231a] text-[#9de0ad]"
              : "border-[#2c3b30] bg-[#131a15] text-[#8dc99c] hover:border-[#4c6b54] hover:text-[#b2ebc0]"
          }`}
        >
          <Camera className="h-3.5 w-3.5" />
          Screens · Explore UI
        </button>
      </div>

      <div className="flex flex-wrap items-center gap-2 text-[11px] text-[#9c968c]">
        <span className="inline-flex items-center gap-1 rounded border border-[#292925] bg-[#161614] px-2 py-0.5 text-[#c9c4ba]">
          <FolderGit2 className="h-3 w-3 text-[#8a857c]" />
          <span className="max-w-[16rem] truncate font-mono" title={props.repoPath ?? ""}>
            {repoBasename(props.repoPath)}
          </span>
        </span>
        <span className="rounded border border-[#2a3830] bg-[#121915] px-2 py-0.5 text-[#88be96]">
          Desktop · Working copy only
        </span>
      </div>
    </div>
  );
}

function ScreenshotThumbnail(props: { shot: LightboxShot; onOpen: () => void }) {
  const url = useAssetUrl(props.shot.image);
  const [failed, setFailed] = useState(false);

  return (
    <button
      type="button"
      onClick={props.onOpen}
      className="group relative flex flex-col overflow-hidden rounded-md border border-[#2c2b27] bg-[#111110] text-left transition-colors hover:border-[#5b574f] focus:outline-none focus:ring-1 focus:ring-[#8dc99c]"
    >
      <div className="relative aspect-[16/10] w-full overflow-hidden bg-[#0a0a09]">
        {url && !failed ? (
          <img
            src={url}
            alt={`${props.shot.routePath} (${props.shot.stateName})`}
            onError={() => setFailed(true)}
            className="h-full w-full object-cover object-top transition-transform duration-150 group-hover:scale-[1.01]"
          />
        ) : (
          <div className="flex h-full w-full items-center justify-center px-3 text-center text-[11px] text-[#7c776e]">
            {failed ? "Preview unavailable" : "Loading screenshot…"}
          </div>
        )}
        <span className="absolute right-2 top-2 inline-flex items-center gap-1 rounded bg-[#0e0e0d]/85 px-1.5 py-0.5 text-[10px] font-medium text-[#ece8e0] opacity-85 ring-1 ring-[#3a3833] group-hover:opacity-100">
          <Maximize2 className="h-3 w-3" />
          Zoom
        </span>
      </div>
      <div className="flex items-center justify-between gap-2 border-t border-[#22221f] px-2.5 py-1.5 text-[11px]">
        <span className="truncate font-medium text-[#e4dfd5]" title={props.shot.stateName}>
          {props.shot.stateName}
        </span>
        <span className="shrink-0 font-mono text-[10px] text-[#8d887f]">PNG</span>
      </div>
    </button>
  );
}

interface LightboxZoomState {
  fitMode: boolean;
  percent: number;
}

interface LightboxControlsProps {
  zoom: LightboxZoomState;
  activeIndex: number;
  totalCount: number;
  onSetZoom: (next: LightboxZoomState) => void;
  onSelectIndex: (nextIndex: number) => void;
  onClose: () => void;
}

function LightboxControls(props: LightboxControlsProps) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <button
        type="button"
        onClick={() => props.onSetZoom({ fitMode: true, percent: 100 })}
        className={`rounded border px-2 py-1 text-[11px] ${
          props.zoom.fitMode
            ? "border-[#5d7a64] bg-[#16231a] text-[#9de0ad]"
            : "border-[#2f2e2a] bg-[#181816] text-[#c7c2b8] hover:text-[#f2eee5]"
        }`}
      >
        Fit
      </button>
      <button
        type="button"
        aria-label="Zoom out"
        onClick={() =>
          props.onSetZoom({ fitMode: false, percent: stepGalleryZoom(props.zoom.percent, "out") })
        }
        className="rounded border border-[#2f2e2a] bg-[#181816] p-1 text-[#c7c2b8] hover:text-[#f2eee5]"
      >
        <ZoomOut className="h-3.5 w-3.5" />
      </button>
      <span className="min-w-[3.2rem] text-center font-mono text-[11px] text-[#e8e3d9]">
        {props.zoom.fitMode ? "Fit" : `${props.zoom.percent}%`}
      </span>
      <button
        type="button"
        aria-label="Zoom in"
        onClick={() =>
          props.onSetZoom({ fitMode: false, percent: stepGalleryZoom(props.zoom.percent, "in") })
        }
        className="rounded border border-[#2f2e2a] bg-[#181816] p-1 text-[#c7c2b8] hover:text-[#f2eee5]"
      >
        <ZoomIn className="h-3.5 w-3.5" />
      </button>
      <button
        type="button"
        onClick={() => props.onSetZoom({ fitMode: false, percent: 100 })}
        className="rounded border border-[#2f2e2a] bg-[#181816] px-2 py-1 text-[11px] text-[#c7c2b8] hover:text-[#f2eee5]"
      >
        100%
      </button>
      <div className="mx-1 h-4 w-px bg-[#2c2b27]" />
      <button
        type="button"
        disabled={props.activeIndex <= 0}
        onClick={() => props.onSelectIndex(props.activeIndex - 1)}
        className="rounded border border-[#2f2e2a] bg-[#181816] p-1 text-[#c7c2b8] hover:text-[#f2eee5] disabled:opacity-35"
      >
        <ChevronLeft className="h-4 w-4" />
      </button>
      <span className="font-mono text-[11px] text-[#9c968c]">
        {props.activeIndex + 1}/{props.totalCount}
      </span>
      <button
        type="button"
        disabled={props.activeIndex >= props.totalCount - 1}
        onClick={() => props.onSelectIndex(props.activeIndex + 1)}
        className="rounded border border-[#2f2e2a] bg-[#181816] p-1 text-[#c7c2b8] hover:text-[#f2eee5] disabled:opacity-35"
      >
        <ChevronRight className="h-4 w-4" />
      </button>
      <button
        type="button"
        aria-label="Close full-size preview"
        onClick={props.onClose}
        className="ml-1 rounded border border-[#3a3833] bg-[#1e1d1b] p-1 text-[#ece8e0] hover:bg-[#2a2926]"
      >
        <X className="h-4 w-4" />
      </button>
    </div>
  );
}

interface ScreenshotLightboxProps {
  shots: LightboxShot[];
  activeIndex: number;
  onClose: () => void;
  onSelectIndex: (nextIndex: number) => void;
}

function ScreenshotLightbox(props: ScreenshotLightboxProps) {
  const activeShot = props.shots[props.activeIndex] ?? null;
  const url = useAssetUrl(activeShot?.image ?? null);
  const [zoom, setZoom] = useState<LightboxZoomState>({ fitMode: true, percent: 100 });
  const propsRef = useRef(props);
  propsRef.current = props;

  useMountEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      const current = propsRef.current;
      if (event.key === "Escape") {
        current.onClose();
      } else if (event.key === "ArrowLeft" && current.activeIndex > 0) {
        current.onSelectIndex(current.activeIndex - 1);
      } else if (event.key === "ArrowRight" && current.activeIndex < current.shots.length - 1) {
        current.onSelectIndex(current.activeIndex + 1);
      }
    };
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  });

  if (!activeShot) {
    return null;
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`Screenshot ${activeShot.routePath} ${activeShot.stateName}`}
      className="fixed inset-0 z-50 flex flex-col bg-[#080807]/95 backdrop-blur-xs"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#2a2925] bg-[#121210] px-4 py-2.5 text-xs">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span
            className={`rounded border px-1.5 py-0.5 text-[10px] font-medium uppercase ${STATUS_BADGE_STYLES[activeShot.status]}`}
          >
            {activeShot.status}
          </span>
          <span className="truncate font-mono text-sm font-medium text-[#f2eee5]">
            {activeShot.routePath}
          </span>
          <span className="text-[#8e8980]">·</span>
          <span className="text-[#d6d1c7]">{activeShot.stateName}</span>
          {activeShot.routeSource && (
            <span className="truncate font-mono text-[11px] text-[#8d887f]">
              ({activeShot.routeSource})
            </span>
          )}
        </div>

        <LightboxControls
          zoom={zoom}
          activeIndex={props.activeIndex}
          totalCount={props.shots.length}
          onSetZoom={setZoom}
          onSelectIndex={props.onSelectIndex}
          onClose={props.onClose}
        />
      </div>

      <div className="flex min-h-0 flex-1 items-start justify-center overflow-auto p-4">
        {url ? (
          <img
            src={url}
            alt={`${activeShot.routePath} (${activeShot.stateName})`}
            style={zoom.fitMode ? undefined : { width: `${zoom.percent}%`, maxWidth: "none" }}
            className={
              zoom.fitMode
                ? "max-h-full max-w-full rounded border border-[#2f2e2a] object-contain shadow-2xl"
                : "h-auto rounded border border-[#2f2e2a] shadow-2xl"
            }
          />
        ) : (
          <div className="flex items-center gap-2 py-12 text-xs text-[#9c968c]">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading full-size screenshot…
          </div>
        )}
      </div>
    </div>
  );
}

function SummaryMetric(props: { label: string; value: number; tone: string }) {
  return (
    <div className="rounded-md border border-[#262623] bg-[#141412] px-3 py-2">
      <div className="text-[11px] text-[#9c968c]">{props.label}</div>
      <div className={`mt-0.5 font-mono text-base font-semibold ${props.tone}`}>{props.value}</div>
    </div>
  );
}

function CoverageTotalsGrid(props: { summary: UiCoverageSummary }) {
  return (
    <section
      aria-label="Coverage totals"
      className="grid grid-cols-2 gap-2.5 sm:grid-cols-4 lg:grid-cols-7"
    >
      <SummaryMetric label="Routes" value={props.summary.totalRoutes} tone="text-[#f2eee5]" />
      <SummaryMetric label="Captured" value={props.summary.captured} tone="text-[#7dc991]" />
      <SummaryMetric label="Redirected" value={props.summary.redirected} tone="text-[#e8b86d]" />
      <SummaryMetric label="Failed" value={props.summary.failed} tone="text-[#f09292]" />
      <SummaryMetric label="Skipped" value={props.summary.skipped} tone="text-[#a5a096]" />
      <SummaryMetric label="Screens" value={props.summary.totalScreenshots} tone="text-[#9ec5f0]" />
      <SummaryMetric
        label="Gaps"
        value={props.summary.totalGaps}
        tone={props.summary.totalGaps > 0 ? "text-[#f2ca7d]" : "text-[#7dc991]"}
      />
    </section>
  );
}

function CoverageGapsSection(props: { gaps: string[] }) {
  if (props.gaps.length === 0) {
    return (
      <section className="rounded-md border border-[#26382b] bg-[#111914] px-3.5 py-2.5 text-xs text-[#96d3a5]">
        <div className="flex items-center gap-2 font-medium">
          <CheckCircle2 className="h-4 w-4 shrink-0" />
          Coverage gaps (0)
        </div>
        <p className="mt-1 text-[11px] text-[#80ad8b]">
          No uncovered routes or blocked UI states were reported in this run.
        </p>
      </section>
    );
  }

  return (
    <section className="rounded-md border border-[#544320] bg-[#1f190e] px-3.5 py-3 text-xs">
      <div className="flex items-center gap-2 font-medium text-[#f2ca7d]">
        <AlertTriangle className="h-4 w-4 shrink-0" />
        Coverage gaps ({props.gaps.length})
      </div>
      <ul className="mt-2 space-y-1.5 text-[#e6d1a4]">
        {props.gaps.map((gap, idx) => (
          <li key={`${idx}:${gap}`} className="flex items-start gap-2 leading-relaxed">
            <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-[#e8b86d]" />
            <span className="min-w-0 break-words">{gap}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function CoverageHeader(props: UiCoverageViewProps) {
  const displayRepoName = props.report?.repoName || repoBasename(props.repoPath);
  const displayRepoPath = props.report?.repoPath || props.repoPath || "Default desktop repository";
  const propertiesRunning = Boolean(props.propertiesRunning);
  const anyRunning = props.running || propertiesRunning;

  return (
    <header className="flex flex-col gap-3 rounded-lg border border-[#272724] bg-[#141412] p-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-sm font-semibold text-[#f4f0e8]">UI Coverage Explorer</h2>
            <span className="inline-flex items-center gap-1 rounded border border-[#2c4f37] bg-[#132218] px-2 py-0.5 text-[11px] text-[#8fd4a0]">
              <ShieldCheck className="h-3 w-3" />
              Isolated synthetic mode
            </span>
            <span className="rounded border border-[#4a3e22] bg-[#211b0f] px-2 py-0.5 text-[11px] text-[#e8b86d]">
              Working copy only
            </span>
          </div>
          <p className="mt-1.5 text-xs leading-relaxed text-[#b4afa6]">
            Explores the local working copy with real Flashwright screenshots and synthetic
            fixtures. Never reads target .env secrets, never contacts live app services, and never
            represents Git history.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="inline-flex rounded-md border border-[#2f2e2a] bg-[#0e0e0d] p-0.5">
            {PROFILE_OPTIONS.map((option) => (
              <button
                key={option.id}
                type="button"
                disabled={anyRunning}
                onClick={() => props.onProfileChange(option.id)}
                title={option.hint}
                className={`rounded px-2.5 py-1 text-xs font-medium transition-colors disabled:opacity-50 ${
                  props.profile === option.id
                    ? "bg-[#262522] text-[#f5f1e8]"
                    : "text-[#9c968c] hover:text-[#ece8e0]"
                }`}
              >
                {option.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            disabled={anyRunning}
            onClick={props.onRun}
            className="inline-flex items-center gap-1.5 rounded-md border border-[#487556] bg-[#1a3322] px-3 py-1.5 text-xs font-medium text-[#c5f2d0] transition-colors hover:bg-[#22422c] disabled:cursor-not-allowed disabled:opacity-50"
          >
            {props.running ? (
              <>
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                Exploring UI… {props.elapsedSeconds}s
              </>
            ) : (
              <>
                <Play className="h-3.5 w-3.5" />
                Explore UI
              </>
            )}
          </button>

          <button
            type="button"
            disabled={anyRunning || !props.onRunProperties}
            onClick={props.onRunProperties}
            className={RUN_PROPERTIES_BTN_CLASS}
          >
            {propertiesRunning ? (
              <>
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                Running property tests… {props.propertiesElapsedSeconds ?? 0}s
              </>
            ) : (
              <>
                <FlaskConical className="h-3.5 w-3.5" />
                Run property tests
              </>
            )}
          </button>

          <button
            type="button"
            disabled={anyRunning || props.loadingLatest}
            onClick={props.onReloadLatest}
            className="inline-flex items-center gap-1.5 rounded-md border border-[#302f2b] bg-[#191917] px-2.5 py-1.5 text-xs text-[#d6d1c7] hover:border-[#4c4a43] hover:text-[#f5f1e8] disabled:opacity-50"
          >
            <History className="h-3.5 w-3.5" />
            Reopen last report
          </button>
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 border-t border-[#242421] pt-2.5 text-[11px] text-[#a7a298]">
        <span className="inline-flex items-center gap-1.5">
          <FolderGit2 className="h-3.5 w-3.5 text-[#8d887f]" />
          <strong className="font-medium text-[#e4dfd5]">{displayRepoName}</strong>
        </span>
        {props.report?.repoIdentity && (
          <span className="font-mono text-[#c5c0b6]" title="Current repository identity">
            {props.report.repoIdentity}
          </span>
        )}
        <span className="min-w-0 truncate font-mono text-[#8d887f]" title={displayRepoPath}>
          {displayRepoPath}
        </span>
        {props.report?.sourceFingerprint && (
          <span className="rounded border border-[#2a2925] bg-[#10100f] px-1.5 py-0.5 font-mono text-[10px] text-[#c7c2b8]">
            fp:{props.report.sourceFingerprint}
          </span>
        )}
        {props.report?.startedAt && (
          <span className="inline-flex items-center gap-1 text-[#9c968c]">
            <Clock className="h-3 w-3" />
            {props.report.startedAt} · {props.report.profile} · {props.report.engine}
          </span>
        )}
      </div>

      {props.report?.workingCopyChanged && (
        <div className="flex items-center gap-2 rounded border border-[#544320] bg-[#211a0e] px-3 py-2 text-xs text-[#f0cb7e]">
          <AlertTriangle className="h-4 w-4 shrink-0" />
          <span>
            Local source changed since this capture (current fp:{" "}
            <code className="font-mono">{props.report.currentSourceFingerprint}</code>). Re-run
            Explore UI to capture updated screens.
          </span>
        </div>
      )}
    </header>
  );
}

function RouteCard(props: {
  route: UiCoverageRoute;
  shotsByKey: Map<string, number>;
  onOpenShot: (index: number) => void;
}) {
  const { route } = props;

  return (
    <article className="flex min-w-0 flex-col gap-3 rounded-lg border border-[#272724] bg-[#141412] p-3.5">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="break-all font-mono text-sm font-semibold text-[#f1ede4]">
              {route.path}
            </h3>
            <span
              className={`rounded border px-2 py-0.5 text-[10px] font-medium uppercase ${STATUS_BADGE_STYLES[route.status]}`}
            >
              {route.status}
            </span>
          </div>
          {route.source && (
            <p className="mt-1 break-all font-mono text-[11px] text-[#9c968c]">{route.source}</p>
          )}
        </div>
        <span className="shrink-0 font-mono text-[11px] text-[#8e8980]">
          {route.states.length} {route.states.length === 1 ? "screen" : "screens"}
        </span>
      </div>

      {route.reason && (
        <p className="rounded border border-[#2a2925] bg-[#10100f] px-2.5 py-1.5 text-xs leading-relaxed text-[#cfc9be]">
          {route.reason}
        </p>
      )}

      {route.states.length > 0 ? (
        <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
          {route.states.map((stateItem, idx) => {
            const key = `${route.path}::${stateItem.name}::${stateItem.image}`;
            const shotIndex = props.shotsByKey.get(key) ?? 0;
            const shot: LightboxShot = {
              id: `${idx}:${key}`,
              routePath: route.path,
              routeSource: route.source,
              status: route.status,
              reason: route.reason,
              stateName: stateItem.name,
              image: stateItem.image,
            };
            return (
              <ScreenshotThumbnail
                key={shot.id}
                shot={shot}
                onOpen={() => props.onOpenShot(shotIndex)}
              />
            );
          })}
        </div>
      ) : (
        <div className="rounded border border-dashed border-[#2b2a26] bg-[#10100f] px-3 py-2 text-[11px] text-[#8d887f]">
          No screenshots captured for this route.
        </div>
      )}
    </article>
  );
}

interface CoverageRoutesSectionProps {
  routes: UiCoverageRoute[];
  shotsByKey: Map<string, number>;
  statusFilter: UiCoverageStatusFilter;
  searchText: string;
  onStatusFilterChange: (next: UiCoverageStatusFilter) => void;
  onSearchTextChange: (next: string) => void;
  onOpenShot: (index: number) => void;
}

function CoverageRoutesSection(props: CoverageRoutesSectionProps) {
  return (
    <section className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5">
          {STATUS_FILTERS.map((status) => (
            <button
              key={status}
              type="button"
              onClick={() => props.onStatusFilterChange(status)}
              className={`rounded border px-2.5 py-1 text-xs capitalize transition-colors ${
                props.statusFilter === status
                  ? "border-[#545047] bg-[#242320] font-medium text-[#f4f0e8]"
                  : "border-[#272724] bg-[#141412] text-[#9c968c] hover:text-[#ece8e0]"
              }`}
            >
              {status}
            </button>
          ))}
        </div>

        <div className="relative flex items-center">
          <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[#7a756d]" />
          <input
            type="text"
            value={props.searchText}
            onChange={(event) => props.onSearchTextChange(event.target.value)}
            placeholder="Filter routes, source, or state…"
            className="h-8 w-60 rounded border border-[#2d2c28] bg-[#131312] pl-8 pr-2.5 text-xs text-[#ece8e0] placeholder-[#736e66] outline-none focus:border-[#5e5a52]"
          />
        </div>
      </div>

      {props.routes.length === 0 ? (
        <p className="rounded border border-[#262623] bg-[#131311] p-4 text-xs text-[#9c968c]">
          No routes match the current filter.
        </p>
      ) : (
        <div className="grid grid-cols-1 gap-3 xl:grid-cols-2">
          {props.routes.map((route) => (
            <RouteCard
              key={`${route.path}::${route.source}`}
              route={route}
              shotsByKey={props.shotsByKey}
              onOpenShot={props.onOpenShot}
            />
          ))}
        </div>
      )}
    </section>
  );
}

export interface UiCoverageViewProps {
  repoPath: string | undefined;
  profile: UiCoverageProfile;
  report: UiCoverageReport | null;
  running: boolean;
  loadingLatest: boolean;
  elapsedSeconds: number;
  error: string | null;
  propertiesReport?: UiPropertiesReport | null;
  propertiesRunning?: boolean;
  propertiesElapsedSeconds?: number;
  propertiesError?: string | null;
  onProfileChange: (profile: UiCoverageProfile) => void;
  onRun: () => void;
  onRunProperties?: () => void;
  onReloadLatest: () => void;
}

export function UiCoverageView(props: UiCoverageViewProps) {
  const [statusFilter, setStatusFilter] = useState<UiCoverageStatusFilter>("all");
  const [searchText, setSearchText] = useState("");
  const [lightboxIndex, setLightboxIndex] = useState<number | null>(null);

  const summary = useMemo(
    () => (props.report ? summarizeUiCoverage(props.report) : null),
    [props.report],
  );
  const allShots = useMemo(
    () => (props.report ? flattenCoverageScreenshots(props.report.routes) : []),
    [props.report],
  );
  const shotsByKey = useMemo(() => {
    const map = new Map<string, number>();
    allShots.forEach((shot, idx) => {
      map.set(`${shot.routePath}::${shot.stateName}::${shot.image}`, idx);
    });
    return map;
  }, [allShots]);
  const filteredRoutes = useMemo(
    () => (props.report ? filterCoverageRoutes(props.report.routes, statusFilter, searchText) : []),
    [props.report, statusFilter, searchText],
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-[#0e0e0d] text-[#ece8e0]">
      <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 p-4">
        <CoverageHeader {...props} />

        {props.running && (
          <div className="flex items-center gap-3 rounded-lg border border-[#2e4a37] bg-[#111c15] px-4 py-3 text-xs text-[#b8ebc5]">
            <Loader2 className="h-4 w-4 shrink-0 animate-spin" />
            <div>
              <p className="font-medium">
                Exploring UI with Flashwright ({props.profile} profile) · {props.elapsedSeconds}s
                elapsed
              </p>
              <p className="mt-0.5 text-[11px] text-[#88b995]">
                Running in an isolated private working directory without inherited secrets.
                Overlapping runs are blocked until this run completes.
              </p>
            </div>
          </div>
        )}

        {props.error && (
          <div className="flex items-start gap-2 rounded-lg border border-[#5c2c2c] bg-[#241313] px-3.5 py-2.5 text-xs text-[#f09292]">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="min-w-0 break-words">{props.error}</span>
          </div>
        )}

        <UiPropertiesSection
          profile={props.profile}
          report={props.propertiesReport ?? null}
          running={Boolean(props.propertiesRunning)}
          elapsedSeconds={props.propertiesElapsedSeconds ?? 0}
          error={props.propertiesError ?? null}
        />

        {!props.report && !props.running && (
          <div className="rounded-lg border border-dashed border-[#2f2e2a] bg-[#131311] p-6 text-center text-xs text-[#a5a096]">
            <p className="text-sm font-medium text-[#ece8e0]">
              {props.loadingLatest
                ? "Checking for a saved UI coverage report…"
                : "No UI coverage report loaded for this repository"}
            </p>
            <p className="mx-auto mt-1.5 max-w-xl leading-relaxed">
              Choose the <strong className="text-[#ece8e0]">OpenMouth</strong> or{" "}
              <strong className="text-[#ece8e0]">Generic</strong> profile above and click{" "}
              <strong className="text-[#ece8e0]">Explore UI</strong> to capture real Flashwright
              screenshots and list coverage gaps.
            </p>
          </div>
        )}

        {props.report && summary && (
          <>
            <CoverageTotalsGrid summary={summary} />
            <CoverageGapsSection gaps={props.report.gaps} />
            <CoverageRoutesSection
              routes={filteredRoutes}
              shotsByKey={shotsByKey}
              statusFilter={statusFilter}
              searchText={searchText}
              onStatusFilterChange={setStatusFilter}
              onSearchTextChange={setSearchText}
              onOpenShot={setLightboxIndex}
            />
          </>
        )}
      </div>

      {lightboxIndex !== null && (
        <ScreenshotLightbox
          shots={allShots}
          activeIndex={lightboxIndex}
          onClose={() => setLightboxIndex(null)}
          onSelectIndex={setLightboxIndex}
        />
      )}
    </div>
  );
}

interface PanelState {
  profile: UiCoverageProfile;
  report: UiCoverageReport | null;
  running: boolean;
  loadingLatest: boolean;
  elapsedSeconds: number;
  error: string | null;
  propertiesReport: UiPropertiesReport | null;
  propertiesRunning: boolean;
  propertiesElapsedSeconds: number;
  propertiesError: string | null;
}

const INITIAL_PANEL_STATE: PanelState = {
  profile: "openmouth",
  report: null,
  running: false,
  loadingLatest: false,
  elapsedSeconds: 0,
  error: null,
  propertiesReport: null,
  propertiesRunning: false,
  propertiesElapsedSeconds: 0,
  propertiesError: null,
};

function formatUnknownError(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export function UiCoveragePanel({ repoPath }: { repoPath: string | undefined }) {
  const [panel, setPanel] = useState<PanelState>(INITIAL_PANEL_STATE);
  const coverageSeqRef = useRef(0);
  const propertiesSeqRef = useRef(0);
  const timerRef = useRef<number | null>(null);
  const runningRef = useRef(false);

  const clearElapsedTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearInterval(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const loadLatest = useCallback(async () => {
    if (!isTauriRuntime()) {
      return;
    }
    const seq = coverageSeqRef.current + 1;
    coverageSeqRef.current = seq;
    setPanel((prev) => ({ ...prev, loadingLatest: true, error: null }));
    try {
      const saved = await invokeLatestUiCoverage(repoPath);
      if (coverageSeqRef.current === seq) {
        setPanel((prev) => ({ ...prev, report: saved, loadingLatest: false }));
      }
    } catch (err) {
      if (coverageSeqRef.current === seq) {
        setPanel((prev) => ({ ...prev, loadingLatest: false, error: formatUnknownError(err) }));
      }
    }
  }, [repoPath]);

  useMountEffect(() => {
    void loadLatest();
    return () => {
      coverageSeqRef.current += 1;
      propertiesSeqRef.current += 1;
      clearElapsedTimer();
    };
  });

  const handleRun = useCallback(async () => {
    if (runningRef.current || !isTauriRuntime()) {
      return;
    }
    runningRef.current = true;
    const seq = coverageSeqRef.current + 1;
    coverageSeqRef.current = seq;
    const startedAt = Date.now();
    setPanel((prev) => ({ ...prev, running: true, elapsedSeconds: 0, error: null }));
    timerRef.current = window.setInterval(() => {
      const elapsed = Math.floor((Date.now() - startedAt) / 1000);
      setPanel((prev) => (prev.running ? { ...prev, elapsedSeconds: elapsed } : prev));
    }, 500);
    try {
      const nextReport = await invokeRunUiCoverage(repoPath, panel.profile);
      if (coverageSeqRef.current === seq) {
        setPanel((prev) => ({ ...prev, report: nextReport, running: false, elapsedSeconds: 0 }));
      }
    } catch (err) {
      if (coverageSeqRef.current === seq) {
        setPanel((prev) => ({
          ...prev,
          running: false,
          elapsedSeconds: 0,
          error: formatUnknownError(err),
        }));
      }
    } finally {
      runningRef.current = false;
      clearElapsedTimer();
    }
  }, [repoPath, panel.profile, clearElapsedTimer]);

  const handleRunProperties = useCallback(async () => {
    if (runningRef.current || !isTauriRuntime()) {
      return;
    }
    runningRef.current = true;
    const seq = propertiesSeqRef.current + 1;
    propertiesSeqRef.current = seq;
    const startedAt = Date.now();
    setPanel((prev) => ({
      ...prev,
      propertiesRunning: true,
      propertiesElapsedSeconds: 0,
      propertiesError: null,
    }));
    timerRef.current = window.setInterval(() => {
      const elapsed = Math.floor((Date.now() - startedAt) / 1000);
      setPanel((prev) =>
        prev.propertiesRunning ? { ...prev, propertiesElapsedSeconds: elapsed } : prev,
      );
    }, 500);
    try {
      const nextReport = await invokeRunUiProperties(repoPath, panel.profile);
      if (propertiesSeqRef.current === seq) {
        setPanel((prev) => ({
          ...prev,
          propertiesReport: nextReport,
          propertiesRunning: false,
          propertiesElapsedSeconds: 0,
        }));
      }
    } catch (err) {
      if (propertiesSeqRef.current === seq) {
        setPanel((prev) => ({
          ...prev,
          propertiesRunning: false,
          propertiesElapsedSeconds: 0,
          propertiesError: formatUnknownError(err),
        }));
      }
    } finally {
      runningRef.current = false;
      clearElapsedTimer();
    }
  }, [repoPath, panel.profile, clearElapsedTimer]);

  if (!isTauriRuntime()) {
    return null;
  }

  return (
    <UiCoverageView
      repoPath={repoPath}
      profile={panel.profile}
      report={panel.report}
      running={panel.running}
      loadingLatest={panel.loadingLatest}
      elapsedSeconds={panel.elapsedSeconds}
      error={panel.error}
      propertiesReport={panel.propertiesReport}
      propertiesRunning={panel.propertiesRunning}
      propertiesElapsedSeconds={panel.propertiesElapsedSeconds}
      propertiesError={panel.propertiesError}
      onProfileChange={(nextProfile) => setPanel((prev) => ({ ...prev, profile: nextProfile }))}
      onRun={() => void handleRun()}
      onRunProperties={() => void handleRunProperties()}
      onReloadLatest={() => void loadLatest()}
    />
  );
}
