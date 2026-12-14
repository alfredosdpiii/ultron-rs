import { CheckCircle2, AlertTriangle, Search, RefreshCw, PanelLeftClose, PanelLeftOpen, Map as MapIcon } from "lucide-react";
import { MAX_DESKTOP_ZOOM, MIN_DESKTOP_ZOOM, formatZoomPercent } from "../lib/desktopZoom";
import type { WorkbenchSnapshot } from "../types";

export type WorkbenchMode = "explore" | "review" | "projections" | "ael";

const WORKBENCH_MODES: ReadonlyArray<{ id: WorkbenchMode; label: string }> = [
  { id: "explore", label: "Explore" },
  { id: "review", label: "Review" },
  { id: "projections", label: "Projections" },
  { id: "ael", label: "AEL Spec" },
];

interface TopBarProps {
  snapshot: WorkbenchSnapshot;
  mode: WorkbenchMode;
  searchQuery: string;
  railCollapsed: boolean;
  fullMapOpen: boolean;
  onModeChange: (mode: WorkbenchMode) => void;
  onSearchChange: (value: string) => void;
  onToggleRail: () => void;
  onToggleFullMap: () => void;
  onRefresh: () => void;
  desktopZoom?: number;
  onZoomIn?: () => void;
  onZoomOut?: () => void;
  onZoomReset?: () => void;
}

export function TopBar({
  snapshot,
  mode,
  searchQuery,
  railCollapsed,
  fullMapOpen,
  onModeChange,
  onSearchChange,
  onToggleRail,
  onToggleFullMap,
  onRefresh,
  desktopZoom,
  onZoomIn,
  onZoomOut,
  onZoomReset,
}: TopBarProps) {
  const passes = snapshot.health.all_checks_pass;

  return (
    <header className="flex h-11 shrink-0 items-center justify-between gap-4 border-b border-[#2a2a27] bg-[#111110] px-3 select-none">
      <div className="flex shrink-0 items-center gap-2.5 text-[13px]">
        <button
          type="button"
          onClick={onToggleRail}
          className="rounded p-1 text-[#8d887f] hover:bg-[#1c1c1a] hover:text-[#ece8e0]"
          title={railCollapsed ? "Expand rail" : "Collapse rail"}
        >
          {railCollapsed ? <PanelLeftOpen className="h-4 w-4" /> : <PanelLeftClose className="h-4 w-4" />}
        </button>

        <span className="font-mono text-xs font-semibold tracking-wider text-[#ece8e0]">ULTRON</span>
        <span className="text-xs text-[#8d887f]">{snapshot.repo_name}</span>
        <span className="rounded border border-[#2a2a27] bg-[#171715] px-2 py-0.5 font-mono text-[11px] text-[#c7c2b8]">
          {snapshot.branch} {snapshot.is_dirty ? "dirty" : "clean"}
        </span>

        <div className="ml-2 flex rounded border border-[#2a2a27] bg-[#0e0e0d] p-0.5 text-xs">
          {WORKBENCH_MODES.map((item) => (
            <button
              key={item.id}
              type="button"
              onClick={() => onModeChange(item.id)}
              className={`rounded px-2.5 py-0.5 transition-colors ${
                mode === item.id
                  ? "bg-[#ece8e0] font-medium text-[#111110]"
                  : "text-[#8d887f] hover:text-[#ece8e0]"
              }`}
            >
              {item.label}
            </button>
          ))}
        </div>
      </div>

      <div className="relative flex min-w-0 max-w-md flex-1 items-center">
        <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[#6f6b64]" />
        <input
          type="text"
          value={searchQuery}
          onChange={(event) => onSearchChange(event.target.value)}
          placeholder="Jump to entity, file, function or route (⌘K)"
          className="h-7 w-full rounded border border-[#2a2a27] bg-[#151513] pl-8 pr-3 text-xs text-[#ece8e0] placeholder-[#6f6b64] outline-none focus:border-[#57534e]"
        />
      </div>

      <div className="flex shrink-0 items-center gap-2.5 text-xs text-[#9c968c]">
        {desktopZoom !== undefined && (
          <div className="flex rounded border border-[#2a2a27] bg-[#0e0e0d] p-0.5 text-[11px]">
            <button
              type="button"
              onClick={onZoomOut}
              disabled={desktopZoom <= MIN_DESKTOP_ZOOM}
              aria-label="Decrease text size"
              title="Smaller text (Ctrl+-)"
              className="rounded px-1.5 py-0.5 text-[#c7c2b8] hover:bg-[#1c1c1a] disabled:opacity-40 disabled:hover:bg-transparent"
            >
              A-
            </button>
            <button
              type="button"
              onClick={onZoomReset}
              aria-label="Reset text size"
              title="Reset text size to 140% (Ctrl+0)"
              className="rounded px-1.5 py-0.5 font-mono text-[#c7c2b8] hover:bg-[#1c1c1a]"
            >
              {formatZoomPercent(desktopZoom)}
            </button>
            <button
              type="button"
              onClick={onZoomIn}
              disabled={desktopZoom >= MAX_DESKTOP_ZOOM}
              aria-label="Increase text size"
              title="Larger text (Ctrl++)"
              className="rounded px-1.5 py-0.5 text-[#c7c2b8] hover:bg-[#1c1c1a] disabled:opacity-40 disabled:hover:bg-transparent"
            >
              A+
            </button>
          </div>
        )}

        <button
          type="button"
          onClick={onToggleFullMap}
          className={`flex items-center gap-1.5 rounded border px-2 py-1 text-[11px] ${
            fullMapOpen
              ? "border-[#ece8e0] bg-[#ece8e0] font-medium text-[#111110]"
              : "border-[#2a2a27] bg-[#171715] text-[#d6d2c9] hover:border-[#4b4843]"
          }`}
          title="Toggle full system map (M)"
        >
          <MapIcon className="h-3.5 w-3.5" />
          Map (M)
        </button>

        <button
          type="button"
          onClick={onRefresh}
          className="rounded border border-[#2a2a27] bg-[#171715] p-1 text-[#9c968c] hover:text-[#ece8e0]"
          title="Rescan repository"
        >
          <RefreshCw className="h-3.5 w-3.5" />
        </button>

        <span
          className={`flex items-center gap-1.5 text-xs font-medium ${
            passes ? "text-[#7dc991]" : "text-[#e07a7a]"
          }`}
          title={`${snapshot.health.component_count} components · ${snapshot.health.violation_count} violations · ${snapshot.health.cycle_count} cycles`}
        >
          {passes ? <CheckCircle2 className="h-3.5 w-3.5" /> : <AlertTriangle className="h-3.5 w-3.5" />}
          {passes ? "Healthy" : `${snapshot.health.violation_count + snapshot.health.cycle_count} issues`}
        </span>
      </div>
    </header>
  );
}
