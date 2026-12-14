import { useState, type FormEvent } from "react";
import { AlertTriangle, FlaskConical, GitFork, HelpCircle, ShieldCheck, Zap } from "lucide-react";
import { aelContractKey, changedPaths, rankAelContracts } from "../../reviewDisplay";
import type {
  AelRevisionStatus,
  AelVerifier,
  EffectDelta,
  EvidenceGap,
  LinkedTest,
  MatchedAelContract,
  ReviewCaptureEvidence,
  ReviewCitation,
  ReviewQuestionAnswer,
  ReviewStoryDetail,
  TraceEdge,
} from "../../reviewTypes";

export interface ReviewEvidencePanelProps {
  detail: ReviewStoryDetail | null;
  answer: ReviewQuestionAnswer | null;
  asking: boolean;
  onAskQuestion: (question: string) => void;
  onJumpToFile: (filePath: string) => void;
}

type EvidenceTab = "paths" | "verify" | "ask";

const QUICK_QUESTIONS = [
  "Why was this changed?",
  "Who calls these changed symbols?",
  "What could fail or cause side effects?",
  "What tests and AEL specs apply?",
];

const AEL_STATUS_STYLE: Record<AelRevisionStatus, { label: string; cls: string }> = {
  local_only: { label: "LOCAL ONLY", cls: "border-[#5c4620] bg-[#282010] text-[#f5cc7d]" },
  in_head: { label: "IN HEAD", cls: "border-[#2a5437] bg-[#13261b] text-[#8be0a4]" },
  in_base_and_head: { label: "IN BASE & HEAD", cls: "border-[#2a5437] bg-[#13261b] text-[#8be0a4]" },
  absent: { label: "ABSENT", cls: "border-[#383632] bg-[#1b1b19] text-[#9c968c]" },
  working_copy_modified: { label: "WORKING COPY MODIFIED", cls: "border-[#5c4620] bg-[#282010] text-[#f5cc7d]" },
  unavailable: { label: "UNAVAILABLE", cls: "border-[#5c2a2a] bg-[#281414] text-[#f09292]" },
};

function TraceEdgeCard(props: { edge: TraceEdge; onJumpToFile: (filePath: string) => void }) {
  const { edge } = props;
  return (
    <div className="rounded border border-[#262623] bg-[#161614] p-2 text-[11px]">
      <div className="flex items-center justify-between gap-2 font-mono">
        <span className="truncate text-[#ece8e0]">
          {edge.source_symbol} → {edge.target_symbol}
        </span>
        <span className="shrink-0 rounded bg-[#22221f] px-1.5 py-0.5 text-[9px] uppercase text-[#b4afa6]">
          {edge.direction} · {edge.provenance}
        </span>
      </div>
      <button
        type="button"
        onClick={() => props.onJumpToFile(edge.target_file)}
        className="mt-1 block truncate font-mono text-[10px] text-[#9c968c] hover:text-[#ece8e0]"
      >
        {edge.source_file}:{edge.source_line}
      </button>
      <p className="mt-0.5 text-[11px] text-[#a8a29e]">{edge.source_detail}</p>
    </div>
  );
}

function EffectDeltaCard(props: { delta: EffectDelta }) {
  const { delta } = props;
  const isAdd = delta.change_kind === "added";
  const snippet = delta.after_snippet ?? delta.before_snippet ?? delta.target;
  return (
    <div className="rounded border border-[#262623] bg-[#161614] p-2 font-mono text-[11px]">
      <div className="flex items-center justify-between gap-2">
        <span className={isAdd ? "text-[#8be0a4]" : "text-[#f09292]"}>
          {isAdd ? "+ Added" : "- Removed"} {delta.category}: {delta.target}
        </span>
        <span className="text-[10px] text-[#78746c]">{delta.provenance}</span>
      </div>
      <div className="mt-0.5 truncate text-[10px] text-[#8d887f]">
        {delta.file}:{delta.line}
      </div>
      <div className="mt-1 truncate rounded bg-[#0e0e0d] px-1.5 py-1 text-[10px] text-[#d4cfc6]">{snippet}</div>
    </div>
  );
}

function PathsAndDeltasView(props: {
  edges: TraceEdge[];
  deltas: EffectDelta[];
  onJumpToFile: (filePath: string) => void;
}) {
  return (
    <div className="space-y-4">
      <section>
        <h3 className="mb-1.5 flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
          <GitFork className="h-3 w-3" />
          Connected callers & callees ({props.edges.length})
        </h3>
        {props.edges.length === 0 ? (
          <p className="text-xs text-[#78746c]">No static callers or callees resolved for this story&apos;s changed symbols.</p>
        ) : (
          <div className="space-y-1.5">
            {props.edges.slice(0, 20).map((edge) => (
              <TraceEdgeCard
                key={`${edge.direction}:${edge.source_file}:${edge.source_line}:${edge.target_symbol}`}
                edge={edge}
                onJumpToFile={props.onJumpToFile}
              />
            ))}
          </div>
        )}
      </section>

      <section>
        <h3 className="mb-1.5 flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
          <Zap className="h-3 w-3" />
          Failure & effect deltas ({props.deltas.length})
        </h3>
        {props.deltas.length === 0 ? (
          <p className="text-xs text-[#78746c]">No added or removed side effects or failure-handling changes detected.</p>
        ) : (
          <div className="space-y-1.5">
            {props.deltas.slice(0, 20).map((delta) => (
              <EffectDeltaCard
                key={`${delta.change_kind}:${delta.category}:${delta.file}:${delta.line}:${delta.target}`}
                delta={delta}
              />
            ))}
          </div>
        )}
      </section>
    </div>
  );
}

function LinkedTestsSection(props: { tests: LinkedTest[] }) {
  return (
    <section>
      <h3 className="mb-1.5 flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
        <FlaskConical className="h-3 w-3" />
        Linked tests ({props.tests.length})
      </h3>
      {props.tests.length === 0 ? (
        <p className="text-xs text-[#78746c]">No test files matched this story via diff or symbol/module binding.</p>
      ) : (
        <div className="space-y-1.5">
          {props.tests.map((test) => (
            <div key={test.path} className="rounded border border-[#262623] bg-[#161614] p-2 text-[11px]">
              <div className="flex items-center justify-between gap-2 font-mono">
                <span className="truncate text-[#ece8e0]" title={test.path}>
                  {test.path}
                </span>
                <span className="shrink-0 rounded border border-[#5c4620] bg-[#282010] px-1.5 py-0.5 text-[9px] text-[#f5cc7d]">
                  NOT RUN
                </span>
              </div>
              <p className="mt-1 text-[11px] text-[#a8a29e]">{test.binding_evidence.join(" · ")}</p>
              <p className="mt-0.5 text-[10px] text-[#8d887f]">{test.status_note}</p>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}

function AelVerifiers(props: { verifiers: AelVerifier[] }) {
  if (props.verifiers.length === 0) {
    return null;
  }
  return (
    <div className="mt-1 space-y-0.5 font-mono text-[10px] text-[#a8a29e]">
      {props.verifiers.map((v) => (
        <p key={`${v.kind}:${v.file}:${v.name}`} className="break-all">
          <span className="text-[#f5cc7d]">declared, not run</span> · {v.kind} <span className="text-[#ece8e0]">{v.name}</span> in {v.file}
        </p>
      ))}
    </div>
  );
}

function AelContractCard(props: { contract: MatchedAelContract }) {
  const { contract } = props;
  const bound = contract.role === "bound";
  return (
    <div className="rounded border border-[#262623] bg-[#161614] p-2 text-[11px]">
      <div className="flex items-center justify-between gap-2">
        <span className="font-medium text-[#ece8e0]">{contract.title}</span>
        <span
          className={`shrink-0 rounded border px-1.5 py-0.5 font-mono text-[9px] uppercase ${
            bound ? "border-[#2a5437] bg-[#13261b] text-[#8be0a4]" : "border-[#383632] bg-[#1b1b19] text-[#b4afa6]"
          }`}
        >
          {contract.role} · {contract.kind}
        </span>
      </div>
      <p className="mt-0.5 font-mono text-[10px] text-[#78746c]">{contract.entity_id}</p>
      {contract.statement && <p className="mt-0.5 text-[#a8a29e]">{contract.statement}</p>}
      {bound && contract.binding_evidence.length > 0 && (
        <p className="mt-1 font-mono text-[10px] text-[#8be0a4]">Bound by: {contract.binding_evidence.join(" · ")}</p>
      )}
      {!bound && contract.links.length > 0 && (
        <p className="mt-1 font-mono text-[10px] text-[#b4afa6]">
          Linked via {contract.links.map((l) => `${l.outgoing ? "" : "← "}${l.rel} ${l.kind} ${l.id}`).join(" · ")}
        </p>
      )}
      <AelVerifiers verifiers={contract.verified_by} />
      {contract.source && <p className="mt-1 font-mono text-[9px] text-[#6f6b64]">{contract.source}</p>}
    </div>
  );
}

function AelContractsSection(props: {
  aelStatus: AelRevisionStatus;
  aelNote: string;
  contracts: MatchedAelContract[];
  changedPaths: string[];
}) {
  const badge = AEL_STATUS_STYLE[props.aelStatus];
  const { relevant, other } = rankAelContracts(props.contracts, props.changedPaths);
  return (
    <section>
      <div className="mb-1.5 flex items-center justify-between gap-2">
        <h3 className="flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
          <ShieldCheck className="h-3 w-3" />
          AEL contracts ({props.contracts.length})
        </h3>
        <span className={`rounded border px-1.5 py-0.5 font-mono text-[9px] ${badge.cls}`}>{badge.label}</span>
      </div>
      <p className="mb-2 text-[11px] text-[#9c968c]">{props.aelNote}</p>
      <div className="space-y-1.5">
        {relevant.map((contract) => (
          <AelContractCard key={aelContractKey(contract)} contract={contract} />
        ))}
      </div>
      {other.length > 0 && (
        <details className="mt-2">
          <summary className="cursor-pointer text-[11px] text-[#9c968c] hover:text-[#ece8e0]">
            {other.length} broader linked rule{other.length === 1 ? "" : "s"}
          </summary>
          <div className="mt-1.5 space-y-1.5">
            {other.map((contract) => (
              <AelContractCard key={aelContractKey(contract)} contract={contract} />
            ))}
          </div>
        </details>
      )}
    </section>
  );
}

function CapturesAndGapsSection(props: { captures: ReviewCaptureEvidence[]; gaps: EvidenceGap[] }) {
  return (
    <>
      {props.captures.length > 0 && (
        <section>
          <h3 className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
            Captures ({props.captures.length})
          </h3>
          <div className="space-y-1.5">
            {props.captures.map((cap) => (
              <div key={cap.id} className="rounded border border-[#262623] bg-[#161614] p-2 text-[11px]">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-medium text-[#ece8e0]">{cap.title}</span>
                  <span className="font-mono text-[9px] uppercase text-[#f5cc7d]">
                    {cap.revision_status.replace(/_/g, " ")}
                  </span>
                </div>
                <p className="mt-0.5 text-[10px] text-[#9c968c]">{cap.status_note}</p>
              </div>
            ))}
          </div>
        </section>
      )}
      <section>
        <h3 className="mb-1.5 flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#e8b86d]">
          <AlertTriangle className="h-3 w-3" />
          Evidence gaps ({props.gaps.length})
        </h3>
        <div className="space-y-1.5">
          {props.gaps.map((gap) => (
            <div key={`${gap.kind}:${gap.summary}`} className="rounded border border-[#4a3b1f] bg-[#1c170d] p-2 text-[11px]">
              <div className="font-medium text-[#f5d08a]">{gap.summary}</div>
              <p className="mt-0.5 text-[10px] text-[#c7b48b]">{gap.detail}</p>
            </div>
          ))}
        </div>
      </section>
    </>
  );
}

function CitationCard(props: { citation: ReviewCitation; onJumpToFile: (filePath: string) => void }) {
  const { citation } = props;
  const targetFile = citation.file;
  return (
    <div className="rounded border border-[#242421] bg-[#0f0f0e] p-2 font-mono text-[11px]">
      <div className="flex items-center justify-between gap-2">
        {targetFile ? (
          <button
            type="button"
            onClick={() => props.onJumpToFile(targetFile)}
            className="truncate text-[#8be0a4] hover:underline"
          >
            {citation.label}
          </button>
        ) : (
          <span className="truncate text-[#ece8e0]">{citation.label}</span>
        )}
        <span className="text-[10px] text-[#78746c]">{citation.provenance}</span>
      </div>
      <p className="mt-1 whitespace-pre-wrap text-[11px] text-[#c7c2b8]">{citation.snippet}</p>
    </div>
  );
}

function AskEvidenceView(props: {
  answer: ReviewQuestionAnswer | null;
  asking: boolean;
  onAskQuestion: (question: string) => void;
  onJumpToFile: (filePath: string) => void;
}) {
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const raw = new FormData(event.currentTarget).get("q");
    if (typeof raw === "string" && raw.trim()) {
      props.onAskQuestion(raw.trim());
    }
  };
  return (
    <div className="space-y-3">
      <p className="text-[11px] text-[#8d887f]">
        Answers strictly from local Git history, diff hunks, callers, linked tests, and AEL bindings (no model calls).
      </p>
      <div className="flex flex-wrap gap-1.5">
        {QUICK_QUESTIONS.map((q) => (
          <button
            key={q}
            type="button"
            disabled={props.asking}
            onClick={() => props.onAskQuestion(q)}
            className="rounded border border-[#2f2e2b] bg-[#181816] px-2 py-1 text-[11px] text-[#d6d2c9] hover:border-[#57534e] disabled:opacity-50"
          >
            {q}
          </button>
        ))}
      </div>
      <form onSubmit={handleSubmit} className="flex gap-1.5">
        <input
          name="q"
          type="text"
          placeholder="Ask about a symbol, caller, failure, or history…"
          className="h-8 min-w-0 flex-1 rounded border border-[#32312d] bg-[#0e0e0d] px-2.5 text-xs text-[#ece8e0] placeholder-[#6f6b64] outline-none focus:border-[#78716c]"
        />
        <button
          type="submit"
          disabled={props.asking}
          className="h-8 rounded bg-[#ece8e0] px-3 text-xs font-medium text-[#111110] hover:bg-white disabled:opacity-50"
        >
          {props.asking ? "…" : "Ask"}
        </button>
      </form>
      {props.answer && (
        <div className="space-y-2 rounded border border-[#2a2a27] bg-[#151513] p-2.5 text-xs">
          <div className="font-medium text-[#ece8e0]">{props.answer.answer}</div>
          {props.answer.citations.map((cit) => (
            <CitationCard
              key={`${cit.kind}:${cit.label}:${cit.snippet.slice(0, 24)}`}
              citation={cit}
              onJumpToFile={props.onJumpToFile}
            />
          ))}
          {props.answer.gaps.map((gap) => (
            <p key={gap} className="text-[11px] text-[#f0cb7e]">
              Gap: {gap}
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

const EVIDENCE_TABS: Array<{ id: EvidenceTab; label: string }> = [
  { id: "paths", label: "Paths & Deltas" },
  { id: "verify", label: "Tests, AEL & Gaps" },
  { id: "ask", label: "Ask" },
];

function EvidenceTabBody(props: { tab: EvidenceTab; panel: ReviewEvidencePanelProps }) {
  const detail = props.panel.detail;
  if (!detail) {
    return (
      <p className="text-xs text-[#8d887f]">
        Select a story to inspect callers, effect deltas, tests, AEL contracts, and gaps.
      </p>
    );
  }
  if (props.tab === "paths") {
    return (
      <PathsAndDeltasView
        edges={detail.trace_edges}
        deltas={detail.effect_deltas}
        onJumpToFile={props.panel.onJumpToFile}
      />
    );
  }
  if (props.tab === "verify") {
    return (
      <div className="space-y-4">
        <LinkedTestsSection tests={detail.linked_tests} />
        <AelContractsSection
          aelStatus={detail.ael.revision_status}
          aelNote={detail.ael.status_note}
          contracts={detail.ael.matched_contracts}
          changedPaths={changedPaths(detail)}
        />
        <CapturesAndGapsSection captures={detail.captures} gaps={detail.evidence_gaps} />
      </div>
    );
  }
  return (
    <AskEvidenceView
      answer={props.panel.answer}
      asking={props.panel.asking}
      onAskQuestion={props.panel.onAskQuestion}
      onJumpToFile={props.panel.onJumpToFile}
    />
  );
}

export function ReviewEvidencePanel(props: ReviewEvidencePanelProps) {
  const [tab, setTab] = useState<EvidenceTab>("paths");
  return (
    <aside className="flex w-96 shrink-0 flex-col border-l border-[#242421] bg-[#121211] max-xl:w-80 max-lg:h-80 max-lg:w-full max-lg:shrink-0 max-lg:border-l-0 max-lg:border-t">
      <div className="flex items-center gap-1 border-b border-[#242421] px-2.5 py-2 text-[11px]">
        {EVIDENCE_TABS.map((item) => (
          <button
            key={item.id}
            type="button"
            onClick={() => setTab(item.id)}
            className={`inline-flex items-center gap-1 rounded px-2 py-1 ${
              tab === item.id ? "bg-[#ece8e0] font-medium text-[#111110]" : "text-[#9c968c] hover:text-[#ece8e0]"
            }`}
          >
            {item.id === "ask" && <HelpCircle className="h-3 w-3" />}
            {item.label}
          </button>
        ))}
      </div>
      <div className="flex-1 overflow-y-auto p-3">
        <EvidenceTabBody tab={tab} panel={props} />
      </div>
    </aside>
  );
}
