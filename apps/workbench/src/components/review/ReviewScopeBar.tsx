import { useState, type FormEvent } from "react";
import { CheckCircle2, ChevronDown, Filter, GitBranch, GitCommit, RefreshCw } from "lucide-react";
import type {
  ReviewRefOption,
  ReviewScopeKind,
  ReviewScopeOption,
  ReviewScopeRequest,
  ReviewSession,
} from "../../reviewTypes";

export interface ReviewScopeBarProps {
  session: ReviewSession | null;
  loading: boolean;
  reviewedCount: number;
  filterText: string;
  onlySinceLastReview: boolean;
  onFilterTextChange: (value: string) => void;
  onToggleSinceLastReview: () => void;
  onSelectScope: (req: ReviewScopeRequest) => void;
  onRefresh: () => void;
}

const FALLBACK_SCOPE_OPTIONS: ReviewScopeOption[] = [
  { kind: "branch", label: "Branch vs base", detail: "", available: true, base_ref: null, head_ref: null },
  { kind: "latest", label: "Latest commit", detail: "", available: true, base_ref: null, head_ref: null },
  { kind: "working_tree", label: "Working tree", detail: "", available: true, base_ref: null, head_ref: null },
  { kind: "local_ref", label: "PR / Local ref", detail: "", available: true, base_ref: null, head_ref: null },
  { kind: "custom", label: "Custom range", detail: "", available: true, base_ref: null, head_ref: null },
];

const SCOPE_BASIS_LABEL: Record<ReviewScopeKind, string> = {
  branch: "Cumulative branch changes",
  latest: "Single commit changes",
  working_tree: "Working tree changes",
  local_ref: "Cumulative ref changes",
  custom: "Cumulative range changes",
};

const DARK_SELECT_STYLE = {
  colorScheme: "dark",
  backgroundColor: "#0e0e0d",
  color: "#ece8e0",
} as const;

const DARK_OPTION_STYLE = {
  backgroundColor: "#141413",
  color: "#ece8e0",
} as const;

const DARK_OPTION_DISABLED_STYLE = {
  backgroundColor: "#141413",
  color: "#6f6b64",
} as const;

function readFormField(form: HTMLFormElement, name: string): string {
  const value = new FormData(form).get(name);
  return typeof value === "string" ? value.trim() : "";
}

function CustomRangeForm(props: {
  initialBase: string;
  initialHead: string;
  loading: boolean;
  onApply: (baseRev: string, headRev: string) => void;
}) {
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    props.onApply(readFormField(event.currentTarget, "base"), readFormField(event.currentTarget, "head"));
  };
  return (
    <form onSubmit={handleSubmit} className="flex flex-wrap items-center gap-1.5">
      <input
        name="base"
        aria-label="Base revision"
        defaultValue={props.initialBase}
        placeholder="base"
        className="h-7 w-28 rounded border border-[#32312d] bg-[#0e0e0d] px-2 font-mono text-[11px] text-[#ece8e0]"
      />
      <span className="font-mono text-[#78746c]">..</span>
      <input
        name="head"
        aria-label="Head revision"
        defaultValue={props.initialHead}
        placeholder="head"
        className="h-7 w-28 rounded border border-[#32312d] bg-[#0e0e0d] px-2 font-mono text-[11px] text-[#ece8e0]"
      />
      <button
        type="submit"
        disabled={props.loading}
        className="h-7 rounded bg-[#ece8e0] px-2.5 text-[11px] font-medium text-[#111110] hover:bg-white disabled:opacity-50"
      >
        Apply
      </button>
    </form>
  );
}

function LocalRefForm(props: {
  refs: ReviewRefOption[];
  initialBase: string;
  loading: boolean;
  onApply: (baseRev: string, headRev: string) => void;
}) {
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    props.onApply(readFormField(event.currentTarget, "base"), readFormField(event.currentTarget, "head"));
  };
  return (
    <form onSubmit={handleSubmit} className="flex flex-wrap items-center gap-1.5">
      <div className="relative inline-flex items-center">
        <select
          name="head"
          aria-label="Local PR or branch ref"
          defaultValue={props.refs[0]?.ref_name ?? "HEAD"}
          style={DARK_SELECT_STYLE}
          className="h-7 max-w-52 appearance-none rounded border border-[#32312d] bg-[#0e0e0d] pl-2 pr-7 font-mono text-[11px] text-[#ece8e0] outline-none focus:border-[#78716c]"
        >
          {props.refs.map((ref) => (
            <option
              key={ref.ref_name}
              value={ref.ref_name}
              style={DARK_OPTION_STYLE}
              className="bg-[#141413] text-[#ece8e0]"
            >
              [{ref.category}] {ref.short_name} ({ref.short_sha})
            </option>
          ))}
        </select>
        <ChevronDown className="pointer-events-none absolute right-2 h-3.5 w-3.5 text-[#9c968c]" />
      </div>
      <span className="text-[#78746c]">vs</span>
      <input
        name="base"
        aria-label="Local ref base"
        defaultValue={props.initialBase}
        className="h-7 w-28 rounded border border-[#32312d] bg-[#0e0e0d] px-2 font-mono text-[11px] text-[#ece8e0]"
      />
      <button
        type="submit"
        disabled={props.loading}
        className="h-7 rounded bg-[#ece8e0] px-2.5 text-[11px] font-medium text-[#111110] hover:bg-white disabled:opacity-50"
      >
        Load ref
      </button>
    </form>
  );
}

function ScopeStatsStrip(props: { session: ReviewSession }) {
  const { session } = props;
  if (session.availability === "unavailable") {
    return null;
  }
  const shaRange = `${session.scope.short_base_sha ?? "?"}..${session.scope.short_head_sha ?? "?"}`;
  const basisLabel = SCOPE_BASIS_LABEL[session.scope.kind];
  return (
    <div className="flex flex-wrap items-center gap-2 font-mono text-[11px] text-[#b4afa6]">
      <span className="inline-flex items-center gap-1 rounded border border-[#2a2a27] bg-[#181816] px-2 py-0.5 text-[#ece8e0]">
        <GitCommit className="h-3 w-3 text-[#8d887f]" />
        {shaRange}
      </span>
      <span
        className="rounded border border-[#2e2d29] bg-[#171715] px-1.5 py-0.5 text-[10px] text-[#c7c2b8]"
        title="Diff hunks show cumulative changes across this scope; story intent is sourced from commits"
      >
        {basisLabel}
      </span>
      <span>
        {session.total_commit_count > 0 ? `${session.total_commit_count} commits · ` : ""}
        {session.changed_file_count} files
      </span>
      <span className="text-[#7dc991]">+{session.total_additions}</span>
      <span className="text-[#e58282]">-{session.total_deletions}</span>
      {session.scope.kind === "working_tree" && (
        <span className="text-[#e8b86d]">
          {session.scope.staged_file_count} staged · {session.scope.unstaged_file_count} unstaged
        </span>
      )}
    </div>
  );
}

function ScopeRightControls(props: ReviewScopeBarProps) {
  const since = props.session?.since_last_review ?? null;
  const totalStories = props.session?.stories.length ?? 0;
  const reviewedCount = props.reviewedCount;
  return (
    <div className="ml-auto flex flex-wrap items-center gap-2">
      {since && (
        <button
          type="button"
          onClick={props.onToggleSinceLastReview}
          className={`h-7 rounded border px-2 font-mono text-[11px] transition-colors ${
            props.onlySinceLastReview
              ? "border-[#e8b86d] bg-[#2a2315] text-[#f5d08a]"
              : "border-[#3a3322] bg-[#191610] text-[#d8b470] hover:border-[#e8b86d]"
          }`}
          title={`Changes since your last review at ${since.previous_short_sha}`}
        >
          Since {since.previous_short_sha}: {since.changed_files.length} files
        </button>
      )}
      {totalStories > 0 && (
        <span className="inline-flex items-center gap-1 rounded border border-[#2a2a27] bg-[#171715] px-2 py-0.5 font-mono text-[11px] text-[#c7c2b8]">
          <CheckCircle2 className="h-3 w-3 text-[#7dc991]" />
          {reviewedCount}/{totalStories} reviewed
        </span>
      )}
      <div className="relative flex items-center">
        <Filter className="pointer-events-none absolute left-2 h-3 w-3 text-[#6f6b64]" />
        <input
          type="text"
          value={props.filterText}
          onChange={(e) => props.onFilterTextChange(e.target.value)}
          placeholder="Filter stories or files…"
          className="h-7 w-44 rounded border border-[#2a2a27] bg-[#0e0e0d] pl-6 pr-2 text-[11px] text-[#ece8e0] placeholder-[#6f6b64] outline-none focus:border-[#57534e]"
        />
      </div>
      <button
        type="button"
        onClick={props.onRefresh}
        disabled={props.loading}
        title="Reload review scope"
        className="h-7 rounded border border-[#2a2a27] bg-[#171715] px-2 text-[#b4afa6] hover:text-[#ece8e0] disabled:opacity-40"
      >
        <RefreshCw className={`h-3.5 w-3.5 ${props.loading ? "animate-spin" : ""}`} />
      </button>
    </div>
  );
}

export function ReviewScopeBar(props: ReviewScopeBarProps) {
  const [pendingKind, setPendingKind] = useState<ReviewScopeKind | null>(null);
  const effectiveKind: ReviewScopeKind = pendingKind ?? props.session?.scope.kind ?? "branch";
  const scopeOptions = props.session?.available_scopes.length ? props.session.available_scopes : FALLBACK_SCOPE_OPTIONS;
  const defaultBase = props.session?.scope.default_base_ref ?? props.session?.scope.base_ref ?? "HEAD~1";
  const defaultHead = props.session?.scope.head_ref === "WORKING_TREE" ? "HEAD" : (props.session?.scope.head_ref || "HEAD");

  const handleKindChange = (next: ReviewScopeKind) => {
    if (next === "custom" || next === "local_ref") {
      setPendingKind(next);
      return;
    }
    setPendingKind(null);
    props.onSelectScope({ scopeKind: next });
  };

  return (
    <div
      style={{ colorScheme: "dark" }}
      className="flex flex-wrap items-center gap-2 border-b border-[#242421] bg-[#131312] px-3 py-2 text-xs"
    >
      <div className="flex items-center gap-1.5">
        <GitBranch className="h-3.5 w-3.5 shrink-0 text-[#9c968c]" />
        <div className="relative inline-flex items-center">
          <select
            aria-label="Review scope"
            value={effectiveKind}
            onChange={(e) => handleKindChange(e.target.value as ReviewScopeKind)}
            style={DARK_SELECT_STYLE}
            className="h-7 appearance-none rounded border border-[#32312d] bg-[#0e0e0d] pl-2.5 pr-7 text-xs font-medium text-[#ece8e0] outline-none focus:border-[#78716c]"
          >
            {scopeOptions.map((opt) => {
              const disabled = !opt.available && opt.kind !== "custom";
              return (
                <option
                  key={opt.kind}
                  value={opt.kind}
                  disabled={disabled}
                  style={disabled ? DARK_OPTION_DISABLED_STYLE : DARK_OPTION_STYLE}
                  className={disabled ? "bg-[#141413] text-[#6f6b64]" : "bg-[#141413] text-[#ece8e0]"}
                >
                  {opt.label}{opt.detail ? ` — ${opt.detail}` : ""}
                </option>
              );
            })}
          </select>
          <ChevronDown className="pointer-events-none absolute right-2 h-3.5 w-3.5 text-[#9c968c]" />
        </div>
      </div>

      {effectiveKind === "custom" && (
        <CustomRangeForm
          key={`custom:${defaultBase}:${defaultHead}`}
          initialBase={defaultBase}
          initialHead={defaultHead}
          loading={props.loading}
          onApply={(baseRev, headRev) => {
            setPendingKind(null);
            props.onSelectScope({ scopeKind: "custom", baseRev, headRev });
          }}
        />
      )}

      {effectiveKind === "local_ref" && (
        <LocalRefForm
          key={`ref:${defaultBase}`}
          refs={props.session?.available_refs ?? []}
          initialBase={defaultBase}
          loading={props.loading}
          onApply={(baseRev, headRev) => {
            setPendingKind(null);
            props.onSelectScope({ scopeKind: "local_ref", baseRev, headRev });
          }}
        />
      )}

      {props.session && <ScopeStatsStrip session={props.session} />}
      <ScopeRightControls {...props} />
    </div>
  );
}
