import { useState } from "react";
import { Box, ChevronDown, ChevronRight, Database, FileCode2, Lock, ShieldCheck, Unlock } from "lucide-react";
import type { ComponentNode, WorkbenchSnapshot } from "../types";

interface ExplorerPaneProps {
  snapshot: WorkbenchSnapshot;
  selectedId: string | null;
  searchQuery: string;
  onSelectComponent: (id: string) => void;
}

type ExplorerMode = "facet" | "component" | "file";

export function ExplorerPane({
  snapshot,
  selectedId,
  searchQuery,
  onSelectComponent,
}: ExplorerPaneProps) {
  const [mode, setMode] = useState<ExplorerMode>("facet");
  const [intentOpen, setIntentOpen] = useState(false);
  const [routesOpen, setRoutesOpen] = useState(false);
  const [entitiesOpen, setEntitiesOpen] = useState(false);
  const [archOpen, setArchOpen] = useState(true);

  const query = searchQuery.trim().toLowerCase();
  const filteredComponents = snapshot.components.filter((comp) => {
    if (!query) {
      return true;
    }
    return (
      comp.name.toLowerCase().includes(query) ||
      comp.id.toLowerCase().includes(query) ||
      comp.file_paths.some((path) => path.toLowerCase().includes(query))
    );
  });

  const renderComponentRow = (comp: ComponentNode) => {
    const isSelected = comp.id === selectedId;
    return (
      <button
        key={comp.id}
        type="button"
        onClick={() => onSelectComponent(comp.id)}
        className={`flex w-full items-center justify-between gap-2 px-2.5 py-1 text-left text-xs transition-colors ${
          isSelected
            ? "bg-[#ece8e0] font-medium text-[#111110]"
            : "text-[#c7c2b8] hover:bg-[#1b1b19] hover:text-[#ece8e0]"
        }`}
      >
        <span className="flex min-w-0 items-center gap-2">
          <Box className={`h-3.5 w-3.5 shrink-0 ${isSelected ? "text-[#111110]" : "text-[#6b86b0]"}`} />
          <span className="truncate">{comp.name}</span>
        </span>
        {comp.violation_count > 0 && (
          <span className="rounded bg-[#472020] px-1.5 py-0.2 font-mono text-[10px] text-[#f09090]">
            {comp.violation_count}
          </span>
        )}
      </button>
    );
  };

  return (
    <aside className="flex h-full w-64 shrink-0 flex-col border-r border-[#272724] bg-[#131312] select-none">
      <div className="border-b border-[#222220] px-3 py-2">
        <div className="mb-2 text-[11px] font-medium text-[#9c968c]">Explorer</div>
        <div className="grid grid-cols-3 rounded border border-[#2a2926] bg-[#0e0e0d] p-0.5 text-[11px]">
          {(["facet", "component", "file"] as ExplorerMode[]).map((tab) => (
            <button
              key={tab}
              type="button"
              onClick={() => setMode(tab)}
              className={`rounded py-1 capitalize transition-colors ${
                mode === tab
                  ? "bg-[#ece8e0] font-medium text-[#111110]"
                  : "text-[#8d887f] hover:text-[#ece8e0]"
              }`}
            >
              {tab}
            </button>
          ))}
        </div>
      </div>

      <div className="flex-1 overflow-y-auto py-2">
        {mode === "facet" && (
          <div className="space-y-2">
            <div>
              <button
                type="button"
                onClick={() => setIntentOpen((open) => !open)}
                className="flex w-full items-center gap-1.5 px-2.5 py-1 text-xs font-medium text-[#b5b0a6] hover:text-[#ece8e0]"
              >
                {intentOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                Intent
              </button>
              {intentOpen && (
                <div className="mt-1 space-y-0.5 pl-4">
                  {snapshot.invariants.slice(0, 14).map((inv) => (
                    <div
                      key={inv.id}
                      className="flex items-center gap-1.5 px-2 py-0.5 text-[11px] text-[#9c968c]"
                    >
                      <ShieldCheck className="h-3 w-3 shrink-0 text-[#7dc991]" />
                      <span className="truncate">{inv.title}</span>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <div>
              <button
                type="button"
                onClick={() => setRoutesOpen((open) => !open)}
                className="flex w-full items-center gap-1.5 px-2.5 py-1 text-xs font-medium text-[#b5b0a6] hover:text-[#ece8e0]"
              >
                {routesOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                Auth Routes ({snapshot.auth_boundaries?.length ?? 0})
              </button>
              {routesOpen && (
                <div className="mt-1 space-y-0.5 pl-3 pr-2">
                  {(snapshot.auth_boundaries ?? []).slice(0, 20).map((route) => (
                    <button
                      key={`${route.method}-${route.route}-${route.line}`}
                      type="button"
                      onClick={() => onSelectComponent(route.component_id)}
                      className="flex w-full items-center justify-between gap-1.5 rounded px-1.5 py-0.5 text-left font-mono text-[10px] text-[#b5b0a6] hover:bg-[#1b1b19] hover:text-white"
                    >
                      <span className="flex min-w-0 items-center gap-1">
                        {route.protected ? (
                          <Lock className="h-2.5 w-2.5 shrink-0 text-[#7dc991]" />
                        ) : (
                          <Unlock className="h-2.5 w-2.5 shrink-0 text-[#f3c669]" />
                        )}
                        <span className="truncate">
                          {route.method} {route.route}
                        </span>
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </div>

            <div>
              <button
                type="button"
                onClick={() => setEntitiesOpen((open) => !open)}
                className="flex w-full items-center gap-1.5 px-2.5 py-1 text-xs font-medium text-[#b5b0a6] hover:text-[#ece8e0]"
              >
                {entitiesOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                Entities ({snapshot.entity_flows?.length ?? 0})
              </button>
              {entitiesOpen && (
                <div className="mt-1 space-y-1 pl-4 pr-2">
                  {(snapshot.entity_flows ?? []).map((ent) => (
                    <div key={ent.name} className="rounded border border-[#242421] bg-[#161614] px-2 py-1 text-[10px]">
                      <div className="flex items-center gap-1.5 font-medium text-[#ece8e0]">
                        <Database className="h-2.5 w-2.5 text-[#7dd3fc]" />
                        {ent.name}
                      </div>
                      <div className="mt-0.5 font-mono text-[9px] text-[#78746c]">
                        {ent.schema_files.length} schema · {ent.backend_files.length} be · {ent.frontend_files.length} fe
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <div>
              <button
                type="button"
                onClick={() => setArchOpen((open) => !open)}
                className="flex w-full items-center gap-1.5 px-2.5 py-1 text-xs font-medium text-[#b5b0a6] hover:text-[#ece8e0]"
              >
                {archOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                Architecture
              </button>
              {archOpen && (
                <div className="mt-1">
                  <div className="px-4 py-1 text-[10px] uppercase tracking-wider text-[#6f6b64]">
                    Components ({filteredComponents.length})
                  </div>
                  <div className="space-y-0.5">{filteredComponents.map(renderComponentRow)}</div>
                </div>
              )}
            </div>
          </div>
        )}

        {mode === "component" && <div className="space-y-0.5">{filteredComponents.map(renderComponentRow)}</div>}

        {mode === "file" && (
          <div className="space-y-2 px-2">
            {filteredComponents.map((comp) => (
              <div key={comp.id}>
                <div className="px-1 py-0.5 text-[10px] font-medium uppercase tracking-wider text-[#78746c]">
                  {comp.name}
                </div>
                {comp.file_paths.slice(0, 12).map((filePath) => (
                  <button
                    key={filePath}
                    type="button"
                    onClick={() => onSelectComponent(comp.id)}
                    className="flex w-full items-center gap-1.5 rounded px-1.5 py-0.5 text-left font-mono text-[11px] text-[#a8a29e] hover:bg-[#1b1b19] hover:text-[#ece8e0]"
                  >
                    <FileCode2 className="h-3 w-3 shrink-0 text-[#66625b]" />
                    <span className="truncate">{filePath}</span>
                  </button>
                ))}
              </div>
            ))}
          </div>
        )}
      </div>
    </aside>
  );
}
