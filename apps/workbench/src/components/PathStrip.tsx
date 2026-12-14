import { ArrowRight, Box, Code2, Maximize2 } from "lucide-react";
import type { ComponentNode, CrossFunctionEdge, SymbolEntry } from "../types";

interface PathStripProps {
  component: ComponentNode;
  focusedSymbol: SymbolEntry | null;
  crossEdges: CrossFunctionEdge[];
  componentsById: Map<string, ComponentNode>;
  onSelectTarget: (componentId: string, symbolId: string) => void;
  onOpenFullMap: () => void;
}

export function PathStrip({
  component,
  focusedSymbol,
  crossEdges,
  componentsById,
  onSelectTarget,
  onOpenFullMap,
}: PathStripProps) {
  const activeSymbol = focusedSymbol ?? component.symbols[0] ?? null;

  const connectedWire = crossEdges.find(
    (edge) =>
      (activeSymbol &&
        (edge.source_symbol_id === activeSymbol.id || edge.target_symbol_id === activeSymbol.id)) ||
      edge.source_component === component.id ||
      edge.target_component === component.id,
  );

  const peerCompId = connectedWire
    ? connectedWire.source_component === component.id
      ? connectedWire.target_component
      : connectedWire.source_component
    : component.uses[0] ?? component.used_by[0] ?? null;

  const peerComp = peerCompId ? componentsById.get(peerCompId) ?? null : null;
  const peerSymName = connectedWire
    ? (connectedWire.source_component === component.id
        ? connectedWire.target_symbol_id
        : connectedWire.source_symbol_id
      )
        .split("::")
        .pop() ?? "handler"
    : peerComp?.symbols[0]?.name ?? "module";

  const isOutbound = connectedWire ? connectedWire.source_component === component.id : true;
  const siblingCount = Math.max(0, component.uses.length + component.used_by.length - (peerComp ? 1 : 0));

  return (
    <div className="flex h-24 shrink-0 items-center justify-between gap-4 border-b border-[#2a2a27] bg-[#10100f] px-4 select-none">
      <div className="flex min-w-0 items-center gap-3 overflow-x-auto">
        {/* Source / Active unfolded function box */}
        <div className="flex items-center gap-2.5 rounded-lg border border-[#ece8e0] bg-[#171715] px-3 py-2">
          <Box className="h-3.5 w-3.5 shrink-0 text-[#7aa2f7]" />
          <div className="min-w-0">
            <div className="font-mono text-[11px] text-[#9c968c]">{component.name}</div>
            <div className="flex items-center gap-1.5 font-mono text-xs font-medium text-[#ece8e0]">
              <Code2 className="h-3 w-3 text-[#7aa2f7]" />
              <span className="truncate">{activeSymbol ? `${activeSymbol.name}()` : component.root_path}</span>
            </div>
          </div>
        </div>

        {peerComp && (
          <>
            <div className="flex flex-col items-center gap-0.5 px-1">
              <span className="font-mono text-[10px] text-[#7dd3fc]">
                {connectedWire?.label ?? (isOutbound ? "uses" : "called by")}
              </span>
              <div className="flex items-center gap-1 text-[#7dd3fc]">
                <span className="h-px w-10 bg-[#7dd3fc]" />
                <ArrowRight className="h-3.5 w-3.5" />
              </div>
              {connectedWire && (
                <span className="font-mono text-[9px] uppercase text-[#78746c]">{connectedWire.provenance}</span>
              )}
            </div>

            <button
              type="button"
              onClick={() =>
                onSelectTarget(
                  peerComp.id,
                  connectedWire
                    ? connectedWire.source_component === component.id
                      ? connectedWire.target_symbol_id
                      : connectedWire.source_symbol_id
                    : (peerComp.symbols[0]?.id ?? ""),
                )
              }
              className="flex items-center gap-2.5 rounded-lg border border-[#3a3935] bg-[#151513] px-3 py-2 text-left hover:border-[#7aa2f7]"
            >
              <Box className="h-3.5 w-3.5 shrink-0 text-[#92d1a3]" />
              <div className="min-w-0">
                <div className="font-mono text-[11px] text-[#9c968c]">{peerComp.name}</div>
                <div className="flex items-center gap-1.5 font-mono text-xs font-medium text-[#ece8e0]">
                  <Code2 className="h-3 w-3 text-[#92d1a3]" />
                  <span className="truncate">{peerSymName}()</span>
                </div>
              </div>
            </button>
          </>
        )}

        {siblingCount > 0 && (
          <button
            type="button"
            onClick={onOpenFullMap}
            className="rounded border border-[#2a2a27] bg-[#161614] px-2 py-1 font-mono text-[11px] text-[#8d887f] hover:border-[#57534e] hover:text-[#ece8e0]"
          >
            +{siblingCount} connections
          </button>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-2">
        <span className="hidden font-mono text-[11px] text-[#66625b] xl:inline">
          J/K step · Space enlarge · M map
        </span>
        <button
          type="button"
          onClick={onOpenFullMap}
          className="flex items-center gap-1.5 rounded border border-[#2f2e2b] bg-[#181816] px-2.5 py-1.5 text-xs text-[#d6d2c9] hover:border-[#57534e] hover:text-white"
        >
          <Maximize2 className="h-3.5 w-3.5" />
          Full Map
        </button>
      </div>
    </div>
  );
}
