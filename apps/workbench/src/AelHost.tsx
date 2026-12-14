/// <reference lib="es2024" />
/// <reference types="vite/client" />
import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  Workbench,
  definePerspective,
  type ShellSearch,
  type WorkbenchPerspective,
} from "ael-ui";
import { App } from "./App";
import { installAelFetchBridge } from "./aelFetchBridge";
import { AEL_HOME, probeAelWorkspace, type HostKind } from "./aelProbe";
import { getDefaultRepo, isTauriRuntime } from "./api/tauri";
import { ReviewWorkspace } from "./components/review/ReviewWorkspace";
import { UiCoveragePanel } from "./components/review/UiCoverage";
import {
  DEFAULT_DESKTOP_ZOOM,
  applyDesktopZoom,
  clampDesktopZoom,
  formatZoomPercent,
  getInitialDesktopZoom,
  readSavedDesktopZoom,
  resolveZoomShortcutAction,
  stepDesktopZoom,
  writeSavedDesktopZoom,
} from "./lib/desktopZoom";

type HostState = "probing" | HostKind;

function shouldAttemptAelHost(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  if (isTauriRuntime()) {
    return true;
  }
  const params = new URLSearchParams(window.location.search);
  return params.get("ael") === "1" || window.location.pathname.startsWith("/w/");
}

function ensureInitialAelRoute(): void {
  const { pathname, search } = window.location;
  const params = new URLSearchParams(search);
  if ((pathname === "/" || pathname === "") && !params.has("view")) {
    const theme = params.get("theme");
    const target = theme ? `${AEL_HOME}&theme=${encodeURIComponent(theme)}` : AEL_HOME;
    window.history.replaceState(null, "", target);
  }
}

function buildMapUrl(ws: string, search: ShellSearch, componentId: string): string {
  const params = new URLSearchParams();
  if (search.theme) {
    params.set("theme", search.theme);
  }
  if (search.marks) {
    params.set("marks", search.marks);
  }
  params.set("view", "graph");
  const trimmed = componentId.trim();
  if (trimmed.length > 0) {
    const entityKey = trimmed.includes(".") ? trimmed : `component.${trimmed}`;
    params.set("at", entityKey);
  }
  return `/w/${encodeURIComponent(ws)}?${params.toString()}`;
}

function navigateToMap(ws: string, search: ShellSearch, componentId: string): void {
  window.history.pushState(null, "", buildMapUrl(ws, search, componentId));
  window.dispatchEvent(new PopStateEvent("popstate"));
}

function useMountEffect(effect: () => void | (() => void)) {
  const effectRef = useRef(effect);
  effectRef.current = effect;
  useEffect(() => effectRef.current(), []);
}

function useDesktopZoomControl(active: boolean) {
  const [zoom, setZoom] = useState(() =>
    active ? (readSavedDesktopZoom() ?? DEFAULT_DESKTOP_ZOOM) : DEFAULT_DESKTOP_ZOOM,
  );

  const updateZoom = useCallback((updater: (prev: number) => number) => {
    setZoom((prev) => {
      const next = clampDesktopZoom(updater(prev));
      writeSavedDesktopZoom(next);
      applyDesktopZoom(next).catch((err) => console.warn("failed to apply desktop zoom", err));
      return next;
    });
  }, []);

  useEffect(() => {
    if (!active) {
      return;
    }
    let cancelled = false;
    const saved = readSavedDesktopZoom();
    const pending =
      saved !== null
        ? applyDesktopZoom(saved)
        : getInitialDesktopZoom().then((initial) => {
            if (!cancelled) {
              setZoom(initial);
            }
            return applyDesktopZoom(initial);
          });
    pending.catch((err) => console.warn("failed to initialize desktop zoom", err));

    const onKeyDown = (event: KeyboardEvent) => {
      const action = resolveZoomShortcutAction(event);
      if (!action) {
        return;
      }
      event.preventDefault();
      updateZoom((prev) =>
        action === "reset" ? DEFAULT_DESKTOP_ZOOM : stepDesktopZoom(prev, action),
      );
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      cancelled = true;
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [active, updateZoom]);

  return {
    zoom,
    zoomOut: () => updateZoom((prev) => stepDesktopZoom(prev, "out")),
    zoomReset: () => updateZoom(() => DEFAULT_DESKTOP_ZOOM),
    zoomIn: () => updateZoom((prev) => stepDesktopZoom(prev, "in")),
  };
}

function PerspectiveSurface({ children }: { children: React.ReactNode }) {
  const portalTarget = typeof document !== "undefined" ? document.getElementById("root") : null;
  const surface = (
    <div
      data-ultron-perspective-surface="true"
      style={{ top: 76, zIndex: 15 }}
      className="fixed inset-x-0 bottom-0 flex min-h-0 min-w-0 flex-col overflow-hidden bg-[#0e0e0d] text-[#ece8e0]"
    >
      {children}
    </div>
  );
  return portalTarget ? createPortal(surface, portalTarget) : surface;
}

function DesktopZoomPill({
  zoom,
  onZoomOut,
  onZoomReset,
  onZoomIn,
}: {
  zoom: number;
  onZoomOut: () => void;
  onZoomReset: () => void;
  onZoomIn: () => void;
}) {
  return (
    <div
      aria-label="Desktop zoom controls"
      className="fixed right-3 bottom-3 z-50 flex items-center gap-0.5 rounded-md border border-[#32302d] bg-[#141413]/95 px-1 py-0.5 font-mono text-[11px] text-[#e8e4dc] shadow-md backdrop-blur-sm"
    >
      <button
        type="button"
        onClick={onZoomOut}
        title="Zoom out (Ctrl/Cmd -)"
        aria-label="Zoom out"
        className="flex h-6 w-6 items-center justify-center rounded text-[#b8b2a7] transition-colors hover:bg-[#262523] hover:text-white"
      >
        -
      </button>
      <button
        type="button"
        onClick={onZoomReset}
        title="Reset zoom to 140% (Ctrl/Cmd 0)"
        aria-label="Reset zoom"
        className="h-6 min-w-[3rem] rounded px-1.5 text-center tabular-nums text-[#e8e4dc] transition-colors hover:bg-[#262523] hover:text-white"
      >
        {formatZoomPercent(zoom)}
      </button>
      <button
        type="button"
        onClick={onZoomIn}
        title="Zoom in (Ctrl/Cmd +)"
        aria-label="Zoom in"
        className="flex h-6 w-6 items-center justify-center rounded text-[#b8b2a7] transition-colors hover:bg-[#262523] hover:text-white"
      >
        +
      </button>
    </div>
  );
}

function buildPerspectives(
  repoPath: string | undefined,
  desktopMode: boolean,
): readonly WorkbenchPerspective[] {
  return [
    definePerspective({
      id: "review",
      label: "Review",
      entityActionLabel: "Review changes",
      render: ({ ws, search }) => (
        <PerspectiveSurface>
          <ReviewWorkspace
            active={true}
            repoPath={repoPath}
            embeddedInAel={true}
            onOpenInMap={(componentId) => navigateToMap(ws, search, componentId)}
          />
        </PerspectiveSurface>
      ),
    }),
    definePerspective({
      id: "ui-coverage",
      label: "UI Coverage",
      render: () => (
        <PerspectiveSurface>
          {desktopMode ? (
            <UiCoveragePanel key={repoPath ?? "default"} repoPath={repoPath} />
          ) : (
            <div className="m-6 max-w-xl rounded-md border border-[#272724] bg-[#131312] p-4 text-xs text-[#9c968c]">
              <p className="font-medium text-[#ece8e0]">UI Coverage (Desktop Tauri runtime)</p>
              <p className="mt-1.5">
                Isolated Flashwright screenshot capture and report loading run through the Tauri desktop host.
              </p>
            </div>
          )}
        </PerspectiveSurface>
      ),
    }),
  ];
}

export function AelHost() {
  const desktopMode = isTauriRuntime();
  const [attemptAel] = useState(() => shouldAttemptAelHost());
  const [hostState, setHostState] = useState<HostState>(() => (attemptAel ? "probing" : "legacy"));
  const [repoPath, setRepoPath] = useState<string | undefined>(undefined);
  const repoPathRef = useRef<string | undefined>(undefined);

  useMountEffect(() => {
    if (!attemptAel) {
      return;
    }

    let cancelled = false;
    const restoreBridge = desktopMode
      ? installAelFetchBridge(invoke, () => repoPathRef.current)
      : null;

    const boot = async () => {
      if (desktopMode) {
        const defaultRepo = await getDefaultRepo().catch((err: unknown) => {
          console.warn("ael host: default repo lookup failed, probing default workspace", err);
          return undefined;
        });
        if (cancelled) {
          return;
        }
        repoPathRef.current = defaultRepo;
        setRepoPath(defaultRepo);
      }

      const kind = await probeAelWorkspace();
      if (cancelled) {
        return;
      }
      if (kind === "ael") {
        ensureInitialAelRoute();
        document.documentElement.classList.add("ultron-ael-host");
        setHostState("ael");
      } else {
        restoreBridge?.();
        document.documentElement.classList.remove("ultron-ael-host");
        setHostState("legacy");
      }
    };

    void boot();

    return () => {
      cancelled = true;
      restoreBridge?.();
      document.documentElement.classList.remove("ultron-ael-host");
    };
  });

  const zoomControl = useDesktopZoomControl(desktopMode && hostState === "ael");
  const perspectives = useMemo(() => buildPerspectives(repoPath, desktopMode), [repoPath, desktopMode]);

  if (hostState === "probing") {
    return (
      <div className="flex h-screen w-screen items-center justify-center bg-[#0e0e0d] text-xs text-[#9c968c]">
        <div className="flex items-center gap-2 rounded-md border border-[#272724] bg-[#131312] px-3.5 py-2 font-mono">
          <span className="h-2 w-2 animate-pulse rounded-full bg-[#7dc991]" />
          <span>Loading AEL Workbench…</span>
        </div>
      </div>
    );
  }

  if (hostState === "legacy") {
    return <App />;
  }

  return (
    <>
      <Workbench perspectives={perspectives} />
      {desktopMode && (
        <DesktopZoomPill
          zoom={zoomControl.zoom}
          onZoomOut={zoomControl.zoomOut}
          onZoomReset={zoomControl.zoomReset}
          onZoomIn={zoomControl.zoomIn}
        />
      )}
    </>
  );
}
