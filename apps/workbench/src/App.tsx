import { useCallback, useEffect, useMemo, useState, type EffectCallback } from "react";
import {
  getDefaultRepo,
  loadRevisionDiff,
  loadSnapshot,
  pinBoundary,
  startWatching,
  isTauriRuntime,
  triggerCapture,
} from "./api/tauri";
import {
  DEFAULT_DESKTOP_ZOOM,
  applyDesktopZoom,
  clampDesktopZoom,
  getInitialDesktopZoom,
  readSavedDesktopZoom,
  resolveZoomShortcutAction,
  stepDesktopZoom,
  writeSavedDesktopZoom,
} from "./lib/desktopZoom";
import { ActionLayerPanel } from "./components/ActionLayerPanel";
import { AelSpecView } from "./components/AelSpecView";
import { ExplorerPane } from "./components/ExplorerPane";
import { FunctionGraph2D } from "./components/FunctionGraph2D";
import { Graph2D } from "./components/Graph2D";
import { InspectorPane } from "./components/InspectorPane";
import { PathStrip } from "./components/PathStrip";
import { ProjectionsView } from "./components/ProjectionsView";
import { ReviewWorkspace } from "./components/review/ReviewWorkspace";
import { TopBar, type WorkbenchMode } from "./components/TopBar";
import type { OverlayKind, RevisionDiff, SymbolEntry, WorkbenchSnapshot } from "./types";

function useMountEffect(effect: EffectCallback) {
  useEffect(effect, []);
}

export function App() {
  const [repoPath, setRepoPath] = useState<string | undefined>(undefined);
  const [snapshot, setSnapshot] = useState<WorkbenchSnapshot | null>(null);
  const [mode, setMode] = useState<WorkbenchMode>("review");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [insideComponentId, setInsideComponentId] = useState<string | null>(null);
  const [focusedSymbol, setFocusedSymbol] = useState<SymbolEntry | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [railCollapsed, setRailCollapsed] = useState(false);
  const [fullMapOpen, setFullMapOpen] = useState(true);
  const [workspaceEnlarged, setWorkspaceEnlarged] = useState(false);
  const [showInspector, setShowInspector] = useState(false);
  const [spotlight, setSpotlight] = useState(false);
  const [expandAll, setExpandAll] = useState(true);
  const [revisionDiff, setRevisionDiff] = useState<RevisionDiff | null>(null);
  const desktopMode = isTauriRuntime();
  const [desktopZoom, setDesktopZoom] = useState(() => (desktopMode ? (readSavedDesktopZoom() ?? DEFAULT_DESKTOP_ZOOM) : DEFAULT_DESKTOP_ZOOM));

  const updateDesktopZoom = useCallback((updater: (prev: number) => number) => {
    setDesktopZoom((prev) => {
      const next = clampDesktopZoom(updater(prev));
      writeSavedDesktopZoom(next);
      applyDesktopZoom(next).catch((err) => console.warn("failed to apply desktop zoom", err));
      return next;
    });
  }, []);

  useMountEffect(() => {
    if (!desktopMode) {
      return;
    }
    let active = true;
    const saved = readSavedDesktopZoom();
    const applied =
      saved !== null
        ? applyDesktopZoom(saved)
        : getInitialDesktopZoom().then((initial) => {
            if (active) {
              setDesktopZoom(initial);
            }
            return applyDesktopZoom(initial);
          });
    applied.catch((err) => console.warn("failed to apply desktop zoom", err));
    return () => {
      active = false;
    };
  });

  const activeLayers = useMemo(
    () => new Set<OverlayKind>(["ui_screenshot", "blueprint_svg", "backend_flow", "cli_snapshot"]),
    [],
  );

  const refresh = useCallback(async (targetRepo?: string) => {
    const snap = await loadSnapshot(targetRepo);
    setSnapshot(snap);
    setSelectedId((prev) =>
      prev && snap.components.some((c) => c.id === prev) ? prev : (snap.components[0]?.id ?? null),
    );
  }, []);

  useEffect(() => {
    let active = true;
    getDefaultRepo()
      .then(async (defaultRepo) => {
        if (!active) {
          return;
        }
        setRepoPath(defaultRepo);
        await refresh(defaultRepo);
        await startWatching(defaultRepo, (patch) => {
          if (active) {
            setSnapshot(patch.snapshot);
          }
        });
      })
      .catch((err: unknown) => {
        console.error("Failed to initialize workbench:", err);
      });
    return () => {
      active = false;
    };
  }, [refresh]);

  const handleRunDiff = useCallback(
    async (baseRev: string, headRev: string) => {
      setRevisionDiff(await loadRevisionDiff(repoPath, baseRev, headRev));
    },
    [repoPath],
  );

  const handleOpenInMap = useCallback(
    (componentId: string, filePath: string, symbolName?: string) => {
      const comp = snapshot?.components.find((c) => c.id === componentId);
      const inFile = comp?.symbols.filter((s) => s.file === filePath) ?? [];
      setMode("explore");
      setInsideComponentId(null);
      setSelectedId(comp?.id ?? null);
      setFocusedSymbol(inFile.find((s) => s.name === symbolName) ?? inFile[0] ?? null);
      setFullMapOpen(!comp);
    },
    [snapshot],
  );

  const handleSelectSymbol = useCallback((compId: string, sym: SymbolEntry) => {
    setSelectedId(compId);
    setFocusedSymbol(sym);
    setFullMapOpen(false);
  }, []);

  const handleEnterComponent = useCallback((id: string) => {
    setSelectedId(id);
    setInsideComponentId(id);
    setFullMapOpen(true);
  }, []);

  const handleSelectTarget = useCallback(
    (compId: string, symId: string) => {
      setSelectedId(compId);
      const comp = snapshot?.components.find((c) => c.id === compId);
      const sym = comp?.symbols.find((s) => s.id === symId) ?? comp?.symbols[0] ?? null;
      setFocusedSymbol(sym);
    },
    [snapshot],
  );

  const handleToggleForbid = async (sourceId: string, targetId: string, forbid: boolean) => {
    const updated = await pinBoundary(repoPath, sourceId, targetId, forbid);
    setSnapshot(updated);
  };

  const handleCapture = async () => {
    await triggerCapture(repoPath);
    await refresh(repoPath);
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const zoomAction = desktopMode ? resolveZoomShortcutAction(event) : null;
      if (zoomAction) {
        event.preventDefault();
        updateDesktopZoom((prev) => (zoomAction === "reset" ? DEFAULT_DESKTOP_ZOOM : stepDesktopZoom(prev, zoomAction)));
        return;
      }
      const target = event.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT")) {
        return;
      }
      const isExplore = mode === "explore";
      if ((event.key === "m" || event.key === "M") && isExplore) {
        event.preventDefault();
        setFullMapOpen((open) => !open);
        setWorkspaceEnlarged(false);
      } else if (event.key === " " && isExplore) {
        event.preventDefault();
        setWorkspaceEnlarged((v) => !v);
      } else if (event.key === "Escape") {
        setWorkspaceEnlarged(false);
        setInsideComponentId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [desktopMode, updateDesktopZoom, mode]);

  const componentsById = useMemo(
    () => new Map((snapshot?.components ?? []).map((c) => [c.id, c])),
    [snapshot],
  );

  const selectedComponent = useMemo(
    () => (selectedId ? (componentsById.get(selectedId) ?? null) : null),
    [componentsById, selectedId],
  );

  if (!snapshot) {
    return (
      <div className="flex h-full w-full items-center justify-center bg-[#0e0e0d] font-mono text-xs text-[#8d887f]">
        Indexing repository architecture…
      </div>
    );
  }

  return (
    <div className="flex h-full w-full flex-col bg-[#0e0e0d] text-[#ece8e0]">
      <TopBar
        snapshot={snapshot}
        mode={mode}
        searchQuery={searchQuery}
        railCollapsed={railCollapsed}
        fullMapOpen={fullMapOpen}
        onModeChange={setMode}
        onSearchChange={setSearchQuery}
        onToggleRail={() => setRailCollapsed((v) => !v)}
        onToggleFullMap={() => {
          setFullMapOpen((v) => !v);
          setWorkspaceEnlarged(false);
        }}
        onRefresh={() => void refresh(repoPath)}
        desktopZoom={desktopMode ? desktopZoom : undefined}
        onZoomIn={() => updateDesktopZoom((prev) => stepDesktopZoom(prev, "in"))}
        onZoomOut={() => updateDesktopZoom((prev) => stepDesktopZoom(prev, "out"))}
        onZoomReset={() => updateDesktopZoom(() => DEFAULT_DESKTOP_ZOOM)}
      />

      <ReviewWorkspace active={mode === "review"} repoPath={repoPath} onOpenInMap={handleOpenInMap} />

      {mode === "projections" ? (
        <ProjectionsView
          repoPath={repoPath}
          snapshot={snapshot}
          revisionDiff={revisionDiff}
          onRunDiff={(base, head) => void handleRunDiff(base, head)}
        />
      ) : mode === "ael" ? (
        <AelSpecView
          repoPath={repoPath}
          snapshot={snapshot}
          searchQuery={searchQuery}
          onSnapshotUpdate={setSnapshot}
        />
      ) : mode === "explore" ? (
      <div className="flex min-h-0 flex-1">
        {!railCollapsed && (
          <ExplorerPane
              snapshot={snapshot}
              selectedId={selectedId}
              searchQuery={searchQuery}
              onSelectComponent={(id) => {
                setSelectedId(id);
                setFocusedSymbol(componentsById.get(id)?.symbols[0] ?? null);
              }}
            />

        )}

        <main className="relative flex min-w-0 flex-1 flex-col bg-[#0e0e0d]">
          {fullMapOpen && !workspaceEnlarged ? (
            <>
              <div className="flex items-center justify-between gap-2 border-b border-[#242421] bg-[#121211] px-3 py-1.5 text-xs">
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setExpandAll((v) => !v)}
                    className={`rounded px-2 py-0.5 ${
                      expandAll ? "bg-[#ece8e0] font-medium text-[#111110]" : "text-[#8d887f] hover:text-[#ece8e0]"
                    }`}
                  >
                    {expandAll ? "Fold All" : "Expand All"}
                  </button>
                  <button
                    type="button"
                    onClick={() => setSpotlight((v) => !v)}
                    className={`rounded px-2 py-0.5 ${
                      spotlight ? "bg-[#252421] text-[#ece8e0]" : "text-[#8d887f] hover:text-[#ece8e0]"
                    }`}
                  >
                    Spotlight
                  </button>
                  {selectedComponent && !insideComponentId && (
                    <button
                      type="button"
                      onClick={() => setInsideComponentId(selectedComponent.id)}
                      className="rounded border border-[#3a3834] bg-[#1b1b19] px-2 py-0.5 text-[#ece8e0] hover:bg-[#262522]"
                    >
                      Inside ({selectedComponent.symbols.length} fns) →
                    </button>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={() => setFullMapOpen(false)}
                    className="rounded border border-[#2f2e2b] bg-[#181816] px-2 py-0.5 text-[11px] text-[#d6d2c9] hover:border-[#57534e]"
                  >
                    Focus Code + Screen (M)
                  </button>
                  <button
                    type="button"
                    onClick={() => setShowInspector((v) => !v)}
                    className={`rounded border px-2 py-0.5 text-[11px] ${
                      showInspector ? "border-[#ece8e0] bg-[#252421] text-[#ece8e0]" : "border-[#2a2a27] text-[#8d887f]"
                    }`}
                  >
                    Inspector
                  </button>
                </div>
              </div>

              <div className="relative min-h-0 flex-1">
                {insideComponentId && selectedComponent ? (
                  <FunctionGraph2D
                    component={selectedComponent}
                    overlays={snapshot.overlays}
                    revisionDiff={revisionDiff}
                    selectedSymbolId={focusedSymbol?.id ?? null}
                    onSelectSymbol={(sym) => {
                      setFocusedSymbol(sym);
                      setFullMapOpen(false);
                    }}
                    onBackToSystem={() => setInsideComponentId(null)}
                  />
                ) : (
                  <Graph2D
                    snapshot={snapshot}
                    selectedId={selectedId}
                    selectedSymbolId={focusedSymbol?.id ?? null}
                    spotlight={spotlight}
                    expandAll={expandAll}
                    showCrossCutting={true}
                    showBoundaries={true}
                    activeLayers={activeLayers}
                    onSelectComponent={setSelectedId}
                    onSelectSymbol={handleSelectSymbol}
                    onEnterComponent={handleEnterComponent}
                  />
                )}
              </div>
            </>
          ) : (
            <>
              {!workspaceEnlarged && selectedComponent && (
                <PathStrip
                  component={selectedComponent}
                  focusedSymbol={focusedSymbol}
                  crossEdges={snapshot.cross_function_edges ?? []}
                  componentsById={componentsById}
                  onSelectTarget={handleSelectTarget}
                  onOpenFullMap={() => setFullMapOpen(true)}
                />
              )}

              {selectedComponent && (
                <ActionLayerPanel
                  repoPath={repoPath}
                  component={selectedComponent}
                  overlays={snapshot.overlays}
                  effects={snapshot.effects ?? []}
                  focusedSymbol={focusedSymbol}
                  enlarged={workspaceEnlarged}
                  onToggleEnlarge={() => setWorkspaceEnlarged((v) => !v)}
                  onTriggerCapture={() => void handleCapture()}
                />
              )}
            </>
          )}
        </main>

        {showInspector && (
          <InspectorPane
            snapshot={snapshot}
            selected={selectedComponent}
            onSelectComponent={setSelectedId}
            onClearSelection={() => setSelectedId(null)}
            onToggleForbid={handleToggleForbid}
          />
        )}
      </div>
      ) : null}
    </div>
  );
}
