import { Box, ShieldCheck, Ban, Cpu, X } from "lucide-react";
import type { ComponentNode, InvariantItem, StateMachine, WorkbenchSnapshot } from "../types";

interface InspectorPaneProps {
  snapshot: WorkbenchSnapshot;
  selected: ComponentNode | null;
  onSelectComponent: (id: string) => void;
  onClearSelection: () => void;
  onToggleForbid: (sourceId: string, targetId: string, forbid: boolean) => void;
}

export function InspectorPane({
  snapshot,
  selected,
  onSelectComponent,
  onClearSelection,
  onToggleForbid,
}: InspectorPaneProps) {
  const byId = new Map(snapshot.components.map((comp) => [comp.id, comp]));

  const relevantInvariants = (inv: InvariantItem) =>
    selected ? inv.component_ids.includes(selected.id) : false;

  const componentFsms: StateMachine[] = selected
    ? snapshot.state_machines.filter((fsm) => fsm.component_id === selected.id)
    : snapshot.state_machines.slice(0, 3);

  return (
    <aside className="flex h-full w-80 shrink-0 flex-col border-l border-[#272724] bg-[#131312]">
      <div className="border-b border-[#272724] p-3.5">
        {selected ? (
          <>
            <div className="flex items-start justify-between gap-2">
              <div className="flex items-center gap-2">
                <Box className="h-4 w-4 text-[#8aa4cf]" />
                <div>
                  <h2 className="text-sm font-semibold text-[#ece8e0]">{selected.name}</h2>
                  <div className="font-mono text-[11px] text-[#78746c]">{selected.id}</div>
                </div>
              </div>
              <button
                type="button"
                onClick={onClearSelection}
                className="rounded p-1 text-[#78746c] hover:bg-[#1e1e1c] hover:text-[#ece8e0]"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>

            <p className="mt-2.5 text-xs leading-relaxed text-[#b5b0a6]">{selected.description}</p>

            <div className="mt-3.5 space-y-3 text-xs">
              <div>
                <div className="mb-1.5 text-[11px] text-[#8d887f]">Uses ({selected.uses.length})</div>
                <div className="flex flex-wrap gap-1.5">
                  {selected.uses.map((targetId) => (
                    <span
                      key={targetId}
                      className="inline-flex items-center gap-1 rounded border border-[#2c2b28] bg-[#181816] px-1.5 py-0.5 text-[11px] text-[#d6d2c9]"
                    >
                      <button
                        type="button"
                        onClick={() => onSelectComponent(targetId)}
                        className="underline decoration-[#4c4943] underline-offset-2 hover:text-white"
                      >
                        {byId.get(targetId)?.name ?? targetId}
                      </button>
                      <button
                        type="button"
                        title="Mark as forbidden boundary"
                        onClick={() => onToggleForbid(selected.id, targetId, true)}
                        className="text-[#78746c] hover:text-[#e07a7a]"
                      >
                        <Ban className="h-2.5 w-2.5" />
                      </button>
                    </span>
                  ))}
                  {selected.uses.length === 0 && <span className="text-[11px] text-[#66625b]">None</span>}
                </div>
              </div>

              <div>
                <div className="mb-1.5 text-[11px] text-[#d96c6c]">Forbids ({selected.forbids.length})</div>
                <div className="flex flex-wrap gap-1.5">
                  {selected.forbids.map((targetId) => (
                    <span
                      key={targetId}
                      className="inline-flex items-center gap-1 rounded border border-[#472525] bg-[#211414] px-1.5 py-0.5 text-[11px] text-[#ebb4b4]"
                    >
                      <button
                        type="button"
                        onClick={() => onSelectComponent(targetId)}
                        className="hover:text-white"
                      >
                        {byId.get(targetId)?.name ?? targetId}
                      </button>
                      <button
                        type="button"
                        title="Allow dependency"
                        onClick={() => onToggleForbid(selected.id, targetId, false)}
                        className="text-[#b57c7c] hover:text-white"
                      >
                        <X className="h-2.5 w-2.5" />
                      </button>
                    </span>
                  ))}
                  {selected.forbids.length === 0 && <span className="text-[11px] text-[#66625b]">None pinned</span>}
                </div>
              </div>

              <div>
                <div className="mb-1.5 text-[11px] text-[#8d887f]">Used by ({selected.used_by.length})</div>
                <div className="flex flex-wrap gap-1.5">
                  {selected.used_by.map((srcId) => (
                    <button
                      key={srcId}
                      type="button"
                      onClick={() => onSelectComponent(srcId)}
                      className="rounded border border-[#2c2b28] bg-[#181816] px-1.5 py-0.5 text-[11px] text-[#c7c2b8] underline decoration-[#4c4943] underline-offset-2 hover:text-white"
                    >
                      {byId.get(srcId)?.name ?? srcId}
                    </button>
                  ))}
                  {selected.used_by.length === 0 && <span className="text-[11px] text-[#66625b]">Entrypoint</span>}
                </div>
              </div>
            </div>
          </>
        ) : (
          <div className="py-4 text-xs text-[#8d887f]">
            Select any component on the System map or Explorer to inspect its dependencies, state machines, and
            invariants.
          </div>
        )}
      </div>

      {componentFsms.length > 0 && (
        <div className="border-b border-[#272724] p-3.5">
          <div className="mb-2 flex items-center gap-1.5 text-[11px] font-medium text-[#9c968c]">
            <Cpu className="h-3.5 w-3.5 text-[#a78bfa]" />
            State Machines ({componentFsms.length})
          </div>
          <div className="space-y-2">
            {componentFsms.slice(0, 3).map((fsm) => (
              <div key={fsm.id} className="rounded border border-[#262624] bg-[#0f0f0e] p-2">
                <div className="flex items-center justify-between text-xs font-medium text-[#ece8e0]">
                  <span>{fsm.name}</span>
                  <span className="font-mono text-[9px] uppercase text-[#8d887f]">{fsm.tier}</span>
                </div>
                <div className="mt-1.5 flex flex-wrap gap-1">
                  {fsm.states.map((st) => (
                    <span
                      key={st}
                      className="rounded border border-[#2c2b28] bg-[#191917] px-1.5 py-0.5 font-mono text-[10px] text-[#d6d2c9]"
                    >
                      {st}
                    </span>
                  ))}
                </div>
                {fsm.transitions.length > 0 && (
                  <div className="mt-1.5 space-y-0.5 font-mono text-[10px] text-[#8d887f]">
                    {fsm.transitions.slice(0, 4).map((tr, idx) => (
                      <div key={`${fsm.id}-tr-${idx}`}>
                        {tr.from} → {tr.to}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="flex-1 overflow-y-auto p-3.5">
        <div className="mb-2 flex items-center justify-between text-[11px] font-medium text-[#9c968c]">
          <span>Invariants ({snapshot.invariants.length})</span>
          <span className="font-mono text-[10px] text-[#66625b]">verified</span>
        </div>
        <div className="space-y-1">
          {snapshot.invariants.map((inv) => {
            const active = relevantInvariants(inv);
            return (
              <div
                key={inv.id}
                className={`flex items-start gap-2 rounded px-1.5 py-1 text-xs transition-colors ${
                  active ? "bg-[#1a1a18] text-[#ece8e0]" : "text-[#625e57]"
                }`}
              >
                <ShieldCheck
                  className={`mt-0.5 h-3.5 w-3.5 shrink-0 ${
                    active ? "text-[#7dc991]" : "text-[#46443f]"
                  }`}
                />
                <div className="min-w-0 flex-1">
                  <div className="truncate font-medium">{inv.title}</div>
                  <div className="flex items-center gap-2 font-mono text-[10px] text-[#6f6b64]">
                    <span>{inv.tier}</span>
                    <span className="truncate">{inv.anchor_file}</span>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </div>
    </aside>
  );
}
