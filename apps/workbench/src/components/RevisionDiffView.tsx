import { useState } from "react";
import { GitCompareArrows, AlertTriangle, CheckCircle2, ShieldAlert } from "lucide-react";
import type { RevisionDiff } from "../types";

interface RevisionDiffViewProps {
  diff: RevisionDiff | null;
  loading: boolean;
  onRunDiff: (baseRev: string, headRev: string) => void;
}

export function RevisionDiffView({ diff, loading, onRunDiff }: RevisionDiffViewProps) {
  const [baseRev, setBaseRev] = useState(diff?.base_rev ?? "HEAD~1");
  const [headRev, setHeadRev] = useState(diff?.head_rev ?? "HEAD");

  return (
    <div className="flex h-full flex-col overflow-y-auto bg-[#0e0e0d] p-6">
      <div className="mb-5 flex flex-wrap items-center justify-between gap-3 border-b border-[#272724] pb-4">
        <div>
          <h1 className="flex items-center gap-2 text-base font-semibold text-[#ece8e0]">
            <GitCompareArrows className="h-4 w-4 text-[#7aa2f7]" />
            PR / Revision Architecture Diff
          </h1>
          <p className="mt-1 text-xs text-[#8d887f]">
            Checkout-free structural delta comparing components, boundary violations, state machines, and invariants.
          </p>
        </div>

        <form
          onSubmit={(event) => {
            event.preventDefault();
            onRunDiff(baseRev, headRev);
          }}
          className="flex items-center gap-2"
        >
          <input
            value={baseRev}
            onChange={(e) => setBaseRev(e.target.value)}
            className="w-28 rounded border border-[#2c2b28] bg-[#141413] px-2 py-1 font-mono text-xs text-[#ece8e0]"
            placeholder="base"
          />
          <span className="font-mono text-xs text-[#66625b]">..</span>
          <input
            value={headRev}
            onChange={(e) => setHeadRev(e.target.value)}
            className="w-28 rounded border border-[#2c2b28] bg-[#141413] px-2 py-1 font-mono text-xs text-[#ece8e0]"
            placeholder="head"
          />
          <button
            type="submit"
            disabled={loading}
            className="rounded border border-[#3a3834] bg-[#ece8e0] px-3 py-1 text-xs font-medium text-[#111110] hover:bg-white disabled:opacity-50"
          >
            {loading ? "Diffing…" : "Compare"}
          </button>
        </form>
      </div>

      {!diff ? (
        <div className="rounded border border-[#272724] bg-[#131312] p-6 text-xs text-[#8d887f]">
          Click <strong>Compare</strong> to compute the behaviour &amp; architecture delta between two Git revisions.
        </div>
      ) : (
        <div className="space-y-4">
          {diff.behavior_cards && diff.behavior_cards.length > 0 && (
            <div className="space-y-2.5">
              <div className="text-xs font-semibold uppercase tracking-wider text-[#9c968c]">
                PR Behaviour Narrative ({diff.behavior_cards.length} areas)
              </div>
              <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
                {diff.behavior_cards.map((card) => (
                  <div key={card.id} className="rounded border border-[#2e2d29] bg-[#141413] p-3.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold text-[#ece8e0]">{card.title}</span>
                      <span
                        className={`rounded px-1.5 py-0.5 font-mono text-[9px] uppercase ${
                          card.category === "observed_change"
                            ? "bg-[#162b1f] text-[#7dc991]"
                            : card.category === "predicted_impact"
                              ? "bg-[#2e220f] text-[#f3c669]"
                              : "bg-[#222220] text-[#9c968c]"
                        }`}
                      >
                        {card.category.replace("_", " ")} · {card.provenance}
                      </span>
                    </div>
                    <p className="mt-1.5 text-xs text-[#c7c2b8]">{card.first_divergence}</p>
                    {card.auth_warning && (
                      <div className="mt-2 rounded border border-[#592626] bg-[#241313] px-2 py-1 font-mono text-[10px] text-[#f09090]">
                        AUTH WARNING: {card.auth_warning}
                      </div>
                    )}
                    {card.added_effects.length > 0 && (
                      <div className="mt-2 flex flex-wrap gap-1">
                        {card.added_effects.map((eff) => (
                          <span
                            key={eff}
                            className="rounded border border-[#453118] bg-[#21180d] px-1.5 py-0.5 font-mono text-[10px] text-[#f3c669]"
                          >
                            {eff}
                          </span>
                        ))}
                      </div>
                    )}
                    {card.affected_screens.length > 0 && (
                      <div className="mt-2 flex flex-wrap gap-1 font-mono text-[10px] text-[#9ec2ff]">
                        {card.affected_screens.map((screen) => (
                          <span key={screen} className="rounded bg-[#152030] px-1.5 py-0.5">
                            UI: {screen}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            </div>
          )}

          <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          <div className="rounded border border-[#272724] bg-[#131312] p-4">
            <h2 className="mb-3 flex items-center gap-2 text-xs font-semibold text-[#ece8e0]">
              {diff.new_violations.length > 0 ? (
                <AlertTriangle className="h-3.5 w-3.5 text-[#e07a7a]" />
              ) : (
                <CheckCircle2 className="h-3.5 w-3.5 text-[#7dc991]" />
              )}
              Boundary Violations (+{diff.new_violations.length} / -{diff.resolved_violations.length})
            </h2>
            {diff.new_violations.length === 0 ? (
              <p className="text-xs text-[#8d887f]">No new architectural boundary violations introduced.</p>
            ) : (
              <ul className="space-y-1.5 font-mono text-xs text-[#ebb4b4]">
                {diff.new_violations.map((edge) => (
                  <li key={edge.id} className="rounded border border-[#472525] bg-[#211414] px-2 py-1">
                    {edge.source} ⊘ {edge.target}
                  </li>
                ))}
              </ul>
            )}
          </div>

          <div className="rounded border border-[#272724] bg-[#131312] p-4">
            <h2 className="mb-3 flex items-center gap-2 text-xs font-semibold text-[#ece8e0]">
              <ShieldAlert className="h-3.5 w-3.5 text-[#f3c669]" />
              Impacted Invariants ({diff.impacted_invariants.length}) &amp; State Machines (
              {diff.impacted_state_machines.length})
            </h2>
            <div className="space-y-1.5 font-mono text-xs text-[#c7c2b8]">
              {diff.impacted_invariants.slice(0, 10).map((inv) => (
                <div key={inv} className="truncate rounded bg-[#1a1a18] px-2 py-1">
                  INV · {inv}
                </div>
              ))}
              {diff.impacted_state_machines.slice(0, 6).map((fsm) => (
                <div key={fsm} className="truncate rounded bg-[#1b1926] px-2 py-1 text-[#c4b5fd]">
                  FSM · {fsm}
                </div>
              ))}
              {diff.impacted_invariants.length === 0 && diff.impacted_state_machines.length === 0 && (
                <p className="font-sans text-xs text-[#8d887f]">No anchored invariants or state machines touched.</p>
              )}
            </div>
          </div>

          <div className="rounded border border-[#272724] bg-[#131312] p-4">
            <h2 className="mb-3 text-xs font-semibold text-[#ece8e0]">
              Edge Delta (+{diff.added_edges.length} / -{diff.removed_edges.length})
            </h2>
            <div className="space-y-1 font-mono text-xs">
              {diff.added_edges.map((edge) => (
                <div key={edge.id} className="text-[#92d1a3]">
                  + {edge.source} → {edge.target}
                </div>
              ))}
              {diff.removed_edges.map((edge) => (
                <div key={edge.id} className="text-[#e07a7a]">
                  - {edge.source} → {edge.target}
                </div>
              ))}
              {diff.added_edges.length === 0 && diff.removed_edges.length === 0 && (
                <p className="font-sans text-xs text-[#8d887f]">Component dependency graph unchanged.</p>
              )}
            </div>
          </div>

          <div className="rounded border border-[#272724] bg-[#131312] p-4">
            <h2 className="mb-3 text-xs font-semibold text-[#ece8e0]">
              Changed Files ({diff.changed_files.length})
            </h2>
            <div className="max-h-48 space-y-1 overflow-y-auto font-mono text-[11px] text-[#a8a29e]">
              {diff.changed_files.map((file) => (
                <div key={file} className="truncate">
                  {file}
                </div>
              ))}
            </div>
          </div>
          </div>
        </div>
      )}
    </div>
  );
}
