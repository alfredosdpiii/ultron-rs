import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Background,
  Controls,
  Handle,
  MarkerType,
  Position,
  ReactFlow,
  type Edge,
  type Node,
  type NodeProps,
} from "@xyflow/react";
import { Box, Camera, ChevronDown, ChevronRight, Code2, GitBranch, Terminal } from "lucide-react";
import { useAssetUrl } from "../hooks/useAssetUrl";
import { computeElkLayout, type NodePosition } from "../layout/elkLayout";
import {
  LAYER_META,
  type ComponentNode,
  type OverlayEntry,
  type OverlayKind,
  type SymbolEntry,
  type WorkbenchSnapshot,
} from "../types";

interface ContainerCallbacks {
  onToggleFold: (componentId: string) => void;
  onSelectSymbol: (componentId: string, symbol: SymbolEntry) => void;
}

interface ContainerNodeData extends Record<string, unknown> {
  component: ComponentNode;
  previewOverlay: OverlayEntry | null;
  folded: boolean;
  showScreens: boolean;
  selected: boolean;
  selectedSymbolId: string | null;
  dimmed: boolean;
  callbacksRef: React.RefObject<ContainerCallbacks>;
}

const FoldableCodeContainerNode = memo(function FoldableCodeContainerNode({
  data,
}: NodeProps<Node<ContainerNodeData>>) {
  const {
    component,
    previewOverlay,
    folded,
    showScreens,
    selected,
    selectedSymbolId,
    dimmed,
    callbacksRef,
  } = data;

  const layerColor = LAYER_META[component.layer].color;
  const thumbUrl = useAssetUrl(showScreens ? previewOverlay?.asset_path : null);

  const innerFunctions = useMemo(() => {
    const fns = component.symbols.filter((sym) => sym.kind === "function" || sym.kind === "method");
    return (fns.length > 0 ? fns : component.symbols).slice(0, 6);
  }, [component.symbols]);

  const primaryFile = component.file_paths[0]?.split("/").pop() ?? component.name;

  return (
    <div className={`w-[272px] ${dimmed ? "opacity-25" : "opacity-100"}`}>
      <div className="mb-1 flex items-center justify-between px-1">
        <button
          type="button"
          onClick={(event) => {
            event.stopPropagation();
            callbacksRef.current.onToggleFold(component.id);
          }}
          className="flex min-w-0 items-center gap-1 font-mono text-[11px] font-medium text-[#d6d2c9] hover:text-white"
        >
          {folded ? <ChevronRight className="h-3.5 w-3.5 shrink-0" /> : <ChevronDown className="h-3.5 w-3.5 shrink-0" />}
          <Box className="h-3 w-3 shrink-0" style={{ color: layerColor }} />
          <span className="truncate">{component.name}</span>
          <span className="truncate text-[10px] text-[#6f6b64]">({primaryFile})</span>
        </button>

        <div className="flex items-center gap-1 text-[#8d887f]">
          {component.overlay_kinds.includes("ui_screenshot") && <Camera className="h-3 w-3 text-[#7aa2f7]" />}
          {component.overlay_kinds.includes("backend_flow") && <GitBranch className="h-3 w-3 text-[#38bdf8]" />}
          {component.overlay_kinds.includes("cli_snapshot") && <Terminal className="h-3 w-3 text-[#a78bfa]" />}
        </div>
      </div>

      <div
        className={`relative rounded-xl border p-2 ${
          selected
            ? "border-[#ece8e0] bg-[#171715]"
            : component.violation_count > 0
              ? "border-[#8f3b3b] bg-[#1a1313]"
              : "border-[#3a3935] bg-[#121211]"
        }`}
      >
        <Handle
          id="container-in"
          type="target"
          position={Position.Left}
          className="!h-2 !w-2 !border !border-[#57534e] !bg-[#1a1a18]"
        />
        <Handle
          id="container-out"
          type="source"
          position={Position.Right}
          className="!h-2 !w-2 !border !border-[#57534e] !bg-[#1a1a18]"
        />

        {folded ? (
          <div className="flex items-center justify-between px-1 py-0.5 font-mono text-[10px] text-[#8d887f]">
            <span>
              {component.file_paths.length} files · {component.symbols.length} fns
            </span>
            <span>
              → {component.uses.length}
              {component.forbids.length > 0 ? ` ⊘ ${component.forbids.length}` : ""}
            </span>
          </div>
        ) : (
          <div className="space-y-2">
            {innerFunctions.length > 0 ? (
              <div className="space-y-1">
                {innerFunctions.map((sym) => {
                  const isSymSelected = sym.id === selectedSymbolId;
                  const symFile = sym.file.split("/").pop() ?? sym.file;
                  return (
                    <div
                      key={sym.id}
                      onClick={(event) => {
                        event.stopPropagation();
                        callbacksRef.current.onSelectSymbol(component.id, sym);
                      }}
                      className={`relative flex cursor-pointer items-center justify-between gap-2 rounded-lg border px-2.5 py-1 ${
                        isSymSelected
                          ? "border-[#7aa2f7] bg-[#182233] text-white"
                          : "border-[#2e2d29] bg-[#181816] text-[#d6d2c9] hover:border-[#57534e]"
                      }`}
                    >
                      <Handle
                        id={`in:${sym.id}`}
                        type="target"
                        position={Position.Left}
                        className="!-left-1.5 !h-1.5 !w-1.5 !border-0 !bg-[#6ea8fe]"
                      />
                      <span className="flex min-w-0 items-center gap-1.5 font-mono text-[11px]">
                        <Code2 className="h-3 w-3 shrink-0 text-[#7aa2f7]" />
                        <span className="truncate font-medium">{sym.name}</span>
                      </span>
                      <span className="shrink-0 font-mono text-[9px] text-[#78746c]">
                        {symFile}:{sym.line}
                      </span>
                      <Handle
                        id={`out:${sym.id}`}
                        type="source"
                        position={Position.Right}
                        className="!-right-1.5 !h-1.5 !w-1.5 !border-0 !bg-[#92d1a3]"
                      />
                    </div>
                  );
                })}
                {component.symbols.length > innerFunctions.length && (
                  <div className="px-1 text-right font-mono text-[9px] text-[#6f6b64]">
                    +{component.symbols.length - innerFunctions.length} more (double-click to zoom inside)
                  </div>
                )}
              </div>
            ) : (
              <div className="rounded-lg border border-dashed border-[#2b2a27] px-2.5 py-1.5 font-mono text-[10px] text-[#78746c]">
                {component.file_paths.length} module files
              </div>
            )}

            {thumbUrl && (
              <div className="overflow-hidden rounded-lg border border-[#2a2926] bg-[#0b0b0a]">
                <img
                  src={thumbUrl}
                  alt={previewOverlay?.title ?? component.name}
                  loading="lazy"
                  decoding="async"
                  className="block h-28 w-full object-cover object-top"
                />
                <div className="flex items-center justify-between border-t border-[#222220] bg-[#161614] px-2 py-0.5 font-mono text-[9px] text-[#a8a29e]">
                  <span className="truncate">{previewOverlay?.title}</span>
                  <span className={previewOverlay?.kind === "blueprint_svg" ? "text-[#92d1a3]" : "text-[#7aa2f7]"}>
                    {previewOverlay?.kind === "blueprint_svg"
                      ? "BLUEPRINT"
                      : previewOverlay?.provenance.toUpperCase()}
                  </span>
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
});

const NODE_TYPES = { containerNode: FoldableCodeContainerNode };

interface Graph2DProps {
  snapshot: WorkbenchSnapshot;
  selectedId: string | null;
  selectedSymbolId: string | null;
  spotlight: boolean;
  expandAll: boolean;
  showCrossCutting: boolean;
  showBoundaries: boolean;
  activeLayers: Set<OverlayKind>;
  onSelectComponent: (id: string) => void;
  onSelectSymbol: (componentId: string, symbol: SymbolEntry) => void;
  onEnterComponent: (id: string) => void;
}

export const Graph2D = memo(function Graph2D({
  snapshot,
  selectedId,
  selectedSymbolId,
  spotlight,
  expandAll,
  showCrossCutting,
  showBoundaries,
  activeLayers,
  onSelectComponent,
  onSelectSymbol,
  onEnterComponent,
}: Graph2DProps) {
  const [positions, setPositions] = useState<Map<string, NodePosition>>(new Map());
  const [foldedOverrides, setFoldedOverrides] = useState<Map<string, boolean>>(new Map());

  useEffect(() => {
    setFoldedOverrides(new Map());
  }, [expandAll]);

  const toggleFold = useCallback(
    (componentId: string) => {
      setFoldedOverrides((prev) => {
        const next = new Map(prev);
        const current = prev.get(componentId) ?? !expandAll;
        next.set(componentId, !current);
        return next;
      });
    },
    [expandAll],
  );

  const callbacksRef = useRef<ContainerCallbacks>({
    onToggleFold: toggleFold,
    onSelectSymbol,
  });
  callbacksRef.current = { onToggleFold: toggleFold, onSelectSymbol };

  const visibleComponents = useMemo(
    () =>
      snapshot.components.filter((comp) => showCrossCutting || comp.layer !== "cross_cutting"),
    [snapshot.components, showCrossCutting],
  );

  const visibleEdges = useMemo(() => {
    const ids = new Set(visibleComponents.map((c) => c.id));
    return snapshot.edges.filter((edge) => {
      if (!ids.has(edge.source) || !ids.has(edge.target)) {
        return false;
      }
      if (!showBoundaries && edge.label.startsWith("forbids")) {
        return false;
      }
      return true;
    });
  }, [snapshot.edges, visibleComponents, showBoundaries]);

  const previewByComp = useMemo(() => {
    const map = new Map<string, OverlayEntry>();
    for (const ov of snapshot.overlays) {
      if ((ov.kind === "ui_screenshot" || ov.kind === "blueprint_svg") && ov.asset_path && !map.has(ov.component_id)) {
        map.set(ov.component_id, ov);
      }
    }
    return map;
  }, [snapshot.overlays]);

  // Only recompute ELK layout when the graph topology itself changes (never on click/hover!).
  useEffect(() => {
    let cancelled = false;
    computeElkLayout(visibleComponents, visibleEdges)
      .then((layoutMap) => {
        if (!cancelled) {
          setPositions(layoutMap);
        }
      })
      .catch((err: unknown) => {
        console.error("ELK layout failed:", err);
      });
    return () => {
      cancelled = true;
    };
  }, [visibleComponents, visibleEdges]);

  const connectedIds = useMemo(() => {
    if (!selectedId || !spotlight) {
      return null;
    }
    const set = new Set<string>([selectedId]);
    for (const edge of visibleEdges) {
      if (edge.source === selectedId) {
        set.add(edge.target);
      } else if (edge.target === selectedId) {
        set.add(edge.source);
      }
    }
    return set;
  }, [selectedId, spotlight, visibleEdges]);

  const showScreens = activeLayers.has("ui_screenshot");

  const rfNodes: Node<ContainerNodeData>[] = useMemo(
    () =>
      visibleComponents.map((comp, idx) => {
        const pos = positions.get(comp.id);
        const folded = foldedOverrides.get(comp.id) ?? !expandAll;
        return {
          id: comp.id,
          type: "containerNode",
          position: pos
            ? { x: pos.x * 1.65, y: pos.y * (expandAll ? 2.6 : 1.45) }
            : { x: (idx % 3) * 340, y: Math.floor(idx / 3) * 320 },
          data: {
            component: comp,
            previewOverlay: previewByComp.get(comp.id) ?? null,
            folded,
            showScreens,
            selected: comp.id === selectedId,
            selectedSymbolId,
            dimmed: connectedIds !== null && !connectedIds.has(comp.id),
            callbacksRef,
          },
        };
      }),
    [
      visibleComponents,
      positions,
      foldedOverrides,
      previewByComp,
      expandAll,
      showScreens,
      selectedId,
      selectedSymbolId,
      connectedIds,
    ],
  );

  const renderedSymbolsByComp = useMemo(() => {
    const map = new Map<string, Set<string>>();
    for (const comp of visibleComponents) {
      const fns = comp.symbols.filter((sym) => sym.kind === "function" || sym.kind === "method");
      const list = (fns.length > 0 ? fns : comp.symbols).slice(0, 6);
      map.set(comp.id, new Set(list.map((s) => s.id)));
    }
    return map;
  }, [visibleComponents]);

  const rfEdges: Edge[] = useMemo(() => {
    const compIds = new Set(visibleComponents.map((c) => c.id));
    const moduleEdges: Edge[] = visibleEdges.map((edge) => {
      const isForbid = edge.status === "divergent" || edge.label.startsWith("forbids");
      const isHighlighted =
        !connectedIds || edge.source === selectedId || edge.target === selectedId;
      const stroke = isForbid ? "#d96c6c" : isHighlighted ? "#6e6a63" : "#2c2b28";

      return {
        id: edge.id,
        source: edge.source,
        sourceHandle: "container-out",
        target: edge.target,
        targetHandle: "container-in",
        type: "default",
        label: isForbid && isHighlighted ? edge.label : undefined,
        labelStyle: { fill: "#e58989", fontSize: 10, fontFamily: "JetBrains Mono, monospace" },
        labelBgStyle: { fill: "#0e0e0d", fillOpacity: 0.9 },
        style: {
          stroke,
          strokeWidth: isForbid ? 1.5 : 1,
          strokeDasharray: isForbid ? "5 4" : undefined,
          opacity: selectedSymbolId ? 0.14 : isHighlighted ? 0.5 : 0.14,
        },
        markerEnd: { type: MarkerType.ArrowClosed, color: stroke, width: 12, height: 12 },
      };
    });

    // Show direct cross-function wires: all wires touching the selected component/symbol,
    // or a clean capped set of top-level action wires when nothing specific is focused.
    const allDirect = (snapshot.cross_function_edges ?? []).filter(
      (xfn) => compIds.has(xfn.source_component) && compIds.has(xfn.target_component),
    );
    const filteredDirect = selectedSymbolId
      ? allDirect.filter(
          (xfn) =>
            xfn.source_symbol_id === selectedSymbolId || xfn.target_symbol_id === selectedSymbolId,
        )
      : selectedId
        ? allDirect
            .filter(
              (xfn) => xfn.source_component === selectedId || xfn.target_component === selectedId,
            )
            .slice(0, 32)
        : allDirect.slice(0, 28);

    const directFnEdges: Edge[] = filteredDirect.map((xfn) => {
      const srcFolded = foldedOverrides.get(xfn.source_component) ?? !expandAll;
      const dstFolded = foldedOverrides.get(xfn.target_component) ?? !expandAll;
      const srcHasHandle =
        !srcFolded && renderedSymbolsByComp.get(xfn.source_component)?.has(xfn.source_symbol_id);
      const dstHasHandle =
        !dstFolded && renderedSymbolsByComp.get(xfn.target_component)?.has(xfn.target_symbol_id);

      const isFocused =
        selectedSymbolId !== null &&
        (xfn.source_symbol_id === selectedSymbolId || xfn.target_symbol_id === selectedSymbolId);
      const stroke = isFocused ? "#38bdf8" : "#6ea8fe";

      return {
        id: xfn.id,
        source: xfn.source_component,
        sourceHandle: srcHasHandle ? `out:${xfn.source_symbol_id}` : "container-out",
        target: xfn.target_component,
        targetHandle: dstHasHandle ? `in:${xfn.target_symbol_id}` : "container-in",
        type: "default",
        animated: isFocused,
        label: isFocused ? xfn.label : undefined,
        labelStyle: { fill: "#7dd3fc", fontSize: 10, fontFamily: "JetBrains Mono, monospace" },
        labelBgStyle: { fill: "#0e0e0d", fillOpacity: 0.92 },
        style: {
          stroke,
          strokeWidth: isFocused ? 2 : 1.25,
          opacity: isFocused ? 1 : 0.78,
        },
        markerEnd: { type: MarkerType.ArrowClosed, color: stroke, width: 13, height: 13 },
      };
    });

    return [...moduleEdges, ...directFnEdges];
  }, [
    visibleComponents,
    visibleEdges,
    snapshot.cross_function_edges,
    foldedOverrides,
    expandAll,
    renderedSymbolsByComp,
    connectedIds,
    selectedId,
    selectedSymbolId,
  ]);

  const handleNodeClick = useCallback(
    (_event: React.MouseEvent, node: Node) => onSelectComponent(node.id),
    [onSelectComponent],
  );
  const handleNodeDoubleClick = useCallback(
    (_event: React.MouseEvent, node: Node) => onEnterComponent(node.id),
    [onEnterComponent],
  );

  return (
    <div className="h-full w-full">
      <ReactFlow
        nodes={rfNodes}
        edges={rfEdges}
        nodeTypes={NODE_TYPES}
        onNodeClick={handleNodeClick}
        onNodeDoubleClick={handleNodeDoubleClick}
        onlyRenderVisibleElements
        fitView
        minZoom={0.12}
        maxZoom={2}
        proOptions={{ hideAttribution: true }}
      >
        <Background color="#1d1d1a" gap={28} size={1} />
        <Controls
          showInteractive={false}
          className="!border-[#272724] !bg-[#141413] [&>button]:!border-[#272724] [&>button]:!bg-[#141413] [&>button]:!fill-[#c7c2b8]"
        />
      </ReactFlow>
    </div>
  );
});
