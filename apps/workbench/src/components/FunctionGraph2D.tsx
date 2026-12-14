import { useEffect, useMemo, useState } from "react";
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
import ELK from "elkjs/lib/elk.bundled.js";
import { ArrowLeft, Flame, Code2, Camera } from "lucide-react";
import type { ComponentNode, OverlayEntry, RevisionDiff, SymbolEntry } from "../types";

const elk = new ELK();

interface FnNodeData extends Record<string, unknown> {
  symbol: SymbolEntry;
  selected: boolean;
  prStatus: "touched" | "affected" | "normal";
}

function FunctionNodeCard({ data }: NodeProps<Node<FnNodeData>>) {
  const { symbol, selected, prStatus } = data;
  const shortFile = symbol.file.split("/").pop() ?? symbol.file;
  const borderClass =
    prStatus === "touched"
      ? "border-[#f59e0b] bg-[#241b0d] shadow-[0_0_0_1px_#f59e0b]"
      : prStatus === "affected"
        ? "border-[#38bdf8] bg-[#10202b]"
        : selected
          ? "border-[#ece8e0] bg-[#1c1c1a] shadow-[0_0_0_1px_#ece8e0]"
          : "border-[#2e2d2a] bg-[#141413] hover:border-[#57534e]";

  return (
    <div className={`w-[220px] rounded border px-2.5 py-2 transition-all ${borderClass}`}>
      <Handle type="target" position={Position.Top} className="!h-1.5 !w-1.5 !border-0 !bg-[#57534e]" />
      <div className="flex items-center justify-between gap-1.5">
        <div className="flex min-w-0 items-center gap-1.5">
          <Code2 className="h-3 w-3 shrink-0 text-[#8aa4cf]" />
          <span className="truncate font-mono text-xs font-medium text-[#ece8e0]">{symbol.name}</span>
        </div>
        {prStatus !== "normal" && (
          <span
            className={`rounded px-1 py-0.5 font-mono text-[9px] uppercase ${
              prStatus === "touched"
                ? "bg-[#4a320a] text-[#fcd34d]"
                : "bg-[#113142] text-[#7dd3fc]"
            }`}
          >
            {prStatus}
          </span>
        )}
      </div>
      <div className="mt-1 flex items-center justify-between font-mono text-[10px] text-[#78746c]">
        <span className="truncate">{shortFile}</span>
        <span>:{symbol.line}</span>
      </div>
      <Handle type="source" position={Position.Bottom} className="!h-1.5 !w-1.5 !border-0 !bg-[#57534e]" />
    </div>
  );
}

const NODE_TYPES = { fnNode: FunctionNodeCard };

interface FunctionGraph2DProps {
  component: ComponentNode;
  overlays: OverlayEntry[];
  revisionDiff: RevisionDiff | null;
  selectedSymbolId: string | null;
  onSelectSymbol: (symbol: SymbolEntry) => void;
  onBackToSystem: () => void;
}

export function FunctionGraph2D({
  component,
  overlays,
  revisionDiff,
  selectedSymbolId,
  onSelectSymbol,
  onBackToSystem,
}: FunctionGraph2DProps) {
  const [positions, setPositions] = useState<Map<string, { x: number; y: number }>>(new Map());
  const [simulatedTouchId, setSimulatedTouchId] = useState<string | null>(null);

  const visibleSymbols = useMemo(() => {
    const fns = component.symbols.filter((sym) => sym.kind === "function" || sym.kind === "method");
    const base = fns.length > 0 ? fns : component.symbols;
    return base.slice(0, 60);
  }, [component.symbols]);

  const visibleEdges = useMemo(() => {
    const ids = new Set(visibleSymbols.map((s) => s.id));
    return component.function_edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target));
  }, [visibleSymbols, component.function_edges]);

  useEffect(() => {
    let cancelled = false;
    const graph = {
      id: "module-fns",
      layoutOptions: {
        "elk.algorithm": "layered",
        "elk.direction": "DOWN",
        "elk.edgeRouting": "ORTHOGONAL",
        "elk.spacing.nodeNode": "34",
        "elk.layered.spacing.nodeNodeBetweenLayers": "54",
      },
      children: visibleSymbols.map((sym) => ({ id: sym.id, width: 220, height: 58 })),
      edges: visibleEdges.map((edge) => ({ id: edge.id, sources: [edge.source], targets: [edge.target] })),
    };

    elk
      .layout(graph)
      .then((res) => {
        if (cancelled) {
          return;
        }
        const map = new Map<string, { x: number; y: number }>();
        for (const child of res.children ?? []) {
          map.set(child.id, { x: child.x ?? 0, y: child.y ?? 0 });
        }
        setPositions(map);
      })
      .catch((err: unknown) => {
        console.error("Function ELK layout failed:", err);
      });

    return () => {
      cancelled = true;
    };
  }, [visibleSymbols, visibleEdges]);

  const { touchedSet, affectedSet, affectedScreens } = useMemo(() => {
    const visibleIds = new Set(visibleSymbols.map((s) => s.id));
    const touched = new Set<string>();
    for (const symId of revisionDiff?.touched_symbols ?? []) {
      if (visibleIds.has(symId)) {
        touched.add(symId);
      }
    }
    if (simulatedTouchId && visibleIds.has(simulatedTouchId)) {
      touched.add(simulatedTouchId);
    } else if (touched.size === 0 && selectedSymbolId && visibleIds.has(selectedSymbolId)) {
      touched.add(selectedSymbolId);
    }

    // Walk callee -> caller only (a change breaks its callers, not the helpers it calls).
    const affected = new Set<string>();
    const queue = Array.from(touched);
    while (queue.length > 0) {
      const curr = queue.shift();
      if (!curr) {
        continue;
      }
      for (const edge of visibleEdges) {
        if (edge.target === curr && !touched.has(edge.source) && !affected.has(edge.source)) {
          affected.add(edge.source);
          queue.push(edge.source);
        }
      }
    }

    const impactedFiles = new Set(
      visibleSymbols
        .filter((s) => touched.has(s.id) || affected.has(s.id))
        .map((s) => s.file),
    );
    const screens = overlays
      .filter(
        (ov) =>
          ov.component_id === component.id &&
          ((ov.symbol_id !== null && impactedFiles.has(ov.symbol_id)) ||
            ov.flow_steps.some((step) => impactedFiles.has(step.file))),
      )
      .map((ov) => ov.title);

    return { touchedSet: touched, affectedSet: affected, affectedScreens: screens };
  }, [revisionDiff, simulatedTouchId, selectedSymbolId, visibleSymbols, visibleEdges, overlays, component.id]);

  const rfNodes: Node<FnNodeData>[] = useMemo(
    () =>
      visibleSymbols.map((sym, idx) => {
        const pos = positions.get(sym.id) ?? { x: (idx % 4) * 250, y: Math.floor(idx / 4) * 90 };
        const prStatus = touchedSet.has(sym.id)
          ? "touched"
          : affectedSet.has(sym.id)
            ? "affected"
            : "normal";
        return {
          id: sym.id,
          type: "fnNode",
          position: pos,
          data: {
            symbol: sym,
            selected: sym.id === selectedSymbolId,
            prStatus,
          },
        };
      }),
    [visibleSymbols, positions, touchedSet, affectedSet, selectedSymbolId],
  );

  const rfEdges: Edge[] = useMemo(
    () =>
      visibleEdges.map((edge) => {
        const isImpact =
          touchedSet.has(edge.source) ||
          touchedSet.has(edge.target) ||
          affectedSet.has(edge.source) ||
          affectedSet.has(edge.target);
        const stroke = isImpact ? "#38bdf8" : "#3a3834";
        return {
          id: edge.id,
          source: edge.source,
          target: edge.target,
          type: "smoothstep",
          animated: isImpact,
          style: { stroke, strokeWidth: isImpact ? 1.8 : 1 },
          markerEnd: { type: MarkerType.ArrowClosed, color: stroke, width: 12, height: 12 },
        };
      }),
    [visibleEdges, touchedSet, affectedSet],
  );

  return (
    <div className="flex h-full w-full flex-col">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#252421] bg-[#161614] px-3 py-1.5 text-xs">
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={onBackToSystem}
            className="flex items-center gap-1 rounded border border-[#2f2e2b] bg-[#1d1d1b] px-2 py-0.5 text-[11px] text-[#ece8e0] hover:border-[#57534e]"
          >
            <ArrowLeft className="h-3 w-3" /> System Map
          </button>
          <span className="text-[#66625b]">/</span>
          <span className="font-semibold text-[#ece8e0]">{component.name}</span>
          <span className="font-mono text-[10px] text-[#8d887f]">
            {visibleSymbols.length} functions · {visibleEdges.length} call edges
          </span>
        </div>

        <div className="flex items-center gap-2 font-mono text-[10px]">
          <span className="flex items-center gap-1 rounded border border-[#594015] bg-[#241b0d] px-2 py-0.5 text-[#fcd34d]">
            <Flame className="h-3 w-3" />
            Blast Radius: {touchedSet.size} touched → {affectedSet.size} connected fns
          </span>
          {affectedScreens.length > 0 && (
            <span className="flex items-center gap-1 rounded border border-[#2c4463] bg-[#131f2e] px-2 py-0.5 text-[#9ec2ff]">
              <Camera className="h-3 w-3" />
              {affectedScreens.length} UI screens affected
            </span>
          )}
        </div>
      </div>

      <div className="min-h-0 flex-1">
        <ReactFlow
          nodes={rfNodes}
          edges={rfEdges}
          nodeTypes={NODE_TYPES}
          onNodeClick={(_event, node) => {
            const sym = visibleSymbols.find((s) => s.id === node.id);
            if (sym) {
              setSimulatedTouchId(sym.id);
              onSelectSymbol(sym);
            }
          }}
          fitView
          minZoom={0.2}
          maxZoom={2}
          proOptions={{ hideAttribution: true }}
        >
          <Background color="#1d1d1a" gap={22} size={1} />
          <Controls
            showInteractive={false}
            className="!border-[#272724] !bg-[#141413] [&>button]:!border-[#272724] [&>button]:!bg-[#141413] [&>button]:!fill-[#c7c2b8]"
          />
        </ReactFlow>
      </div>
    </div>
  );
}
