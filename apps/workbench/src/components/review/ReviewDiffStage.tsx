import { useCallback, useMemo, useState } from "react";
import { AlertTriangle, Camera, Check, ChevronDown, ChevronRight, Code2, ExternalLink, FileCode2, GitCommit, Layout, Loader2, Search, X } from "lucide-react";
import { useAssetUrl } from "../../hooks/useAssetUrl";
import { deriveUiImpact, type FileUiImpact, type UiItem } from "../../reviewUiImpact";
import type {
  DeltaKind,
  DiffHunk,
  DiffLine,
  ReviewCaptureEvidence,
  ReviewCommit,
  ReviewFileDiff,
  ReviewFileSummary,
  ReviewStory,
  ReviewStoryDetail,
  ReviewSymbolChange,
} from "../../reviewTypes";

export interface ReviewDiffStageProps {
  story: ReviewStory;
  detail: ReviewStoryDetail | null;
  detailLoading: boolean;
  selectedFilePath: string | null;
  activeFileDiff: ReviewFileDiff | null;
  fileDiffLoading: boolean;
  highlightedHunkIdx: number | null;
  activeSymbolId: string | null;
  isStoryReviewed: boolean;
  reviewedFilePaths: Set<string>;
  onToggleStoryReviewed: () => void;
  onToggleFileReviewed: (relPath: string, reviewed: boolean) => void;
  onSelectFile: (relPath: string) => void;
  onSelectSymbol: (sym: ReviewSymbolChange) => void;
  onOpenInMap: (componentId: string, filePath: string, symbolName?: string) => void;
}

const DELTA_BADGE: Record<DeltaKind, { prefix: string; cls: string }> = {
  added: { prefix: "+", cls: "border-[#2a5437] bg-[#13261b] text-[#8be0a4]" },
  modified: { prefix: "~", cls: "border-[#4b4125] bg-[#211c11] text-[#f0cb7e]" },
  removed: { prefix: "-", cls: "border-[#5c2c2c] bg-[#241313] text-[#f09292]" },
};

function formatIntentSource(source: string): string {
  const lower = source.toLowerCase();
  if (lower.startsWith("commit ") || lower.startsWith("working tree")) {
    return `Intent from ${source}`;
  }
  return `Intent: ${source}`;
}

function formatDiffBasis(story: ReviewStory): string {
  if (story.intent_source.toLowerCase().startsWith("working tree")) {
    return `Working tree changes · ${story.files.length} files`;
  }
  if (story.commits.length > 1) {
    return `Cumulative branch changes · ${story.commits.length} commits`;
  }
  return `Cumulative scope changes · ${story.files.length} files`;
}

function resolveTargetHunkIndex(
  activeDiff: ReviewFileDiff,
  highlightedHunkIdx: number | null,
  activeSymbol: ReviewSymbolChange | null,
): number | null {
  if (highlightedHunkIdx !== null && activeDiff.hunks.some((h) => h.index === highlightedHunkIdx)) {
    return highlightedHunkIdx;
  }
  if (!activeSymbol || activeSymbol.file !== activeDiff.path) {
    return null;
  }
  const byName = activeDiff.hunks.find((h) => h.symbol_names.includes(activeSymbol.name));
  if (byName) {
    return byName.index;
  }
  const byLine = activeDiff.hunks.find(
    (h) => h.new_start <= activeSymbol.line && activeSymbol.line <= h.new_start + Math.max(h.new_lines, 1),
  );
  return byLine?.index ?? activeDiff.hunks[0]?.index ?? null;
}

function StoryIntentBody(props: { intent: string; title: string }) {
  const [expanded, setExpanded] = useState(false);
  if (!props.intent || props.intent === props.title) {
    return null;
  }
  const isLong = props.intent.length > 220 || props.intent.split("\n").length > 3;
  return (
    <div className="mt-1.5">
      <pre
        className={`whitespace-pre-wrap font-sans text-xs leading-relaxed text-[#c7c2b8] ${
          isLong && !expanded ? "line-clamp-3" : "max-h-56 overflow-y-auto"
        }`}
      >
        {props.intent}
      </pre>
      {isLong && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="mt-1 font-mono text-[10px] text-[#9c968c] hover:text-[#ece8e0]"
        >
          {expanded ? "Collapse intent" : "Show full intent"}
        </button>
      )}
    </div>
  );
}

function StoryCommitsDrawer(props: { commits: ReviewCommit[] }) {
  const [open, setOpen] = useState(false);
  if (props.commits.length === 0) {
    return null;
  }
  return (
    <div className="mt-1.5">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="inline-flex items-center gap-1 font-mono text-[11px] text-[#9c968c] hover:text-[#ece8e0]"
      >
        {open ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
        <GitCommit className="h-3 w-3" />
        {props.commits.length} commit{props.commits.length === 1 ? "" : "s"} in story
      </button>
      {open && (
        <ul className="mt-1.5 max-h-40 space-y-1 overflow-y-auto rounded border border-[#262623] bg-[#0f0f0e] p-2 font-mono text-[11px]">
          {props.commits.map((c) => (
            <li key={c.sha} className="flex items-baseline gap-2 text-[#c7c2b8]">
              <span className="shrink-0 text-[#8be0a4]">{c.short_sha}</span>
              <span className="min-w-0 flex-1 truncate">{c.subject}</span>
              <span className="shrink-0 text-[10px] text-[#78746c]">{c.author}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function StoryIntentHeader(props: {
  story: ReviewStory;
  isReviewed: boolean;
  onToggleReviewed: () => void;
}) {
  const { story } = props;
  return (
    <section className="shrink-0 border-b border-[#242421] bg-[#141413] px-4 py-2.5">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#9c968c]">
            <span className="rounded border border-[#2f2e2a] bg-[#1b1b19] px-1.5 py-0.5 text-[#dcd7ce]">
              {formatIntentSource(story.intent_source)}
            </span>
            <span
              className="rounded border border-[#323026] bg-[#1a1914] px-1.5 py-0.5 text-[#e8d29c]"
              title="Diff below shows cumulative changes in the active scope; intent is sourced from commit metadata"
            >
              {formatDiffBasis(story)}
            </span>
            <span>{story.intent_provenance}</span>
            <span>·</span>
            <span>{story.grouping_reason}</span>
          </div>
          <h1 className="mt-1 text-base font-semibold leading-snug text-[#f2eee7]">{story.title}</h1>
        </div>
        <button
          type="button"
          onClick={props.onToggleReviewed}
          className={`inline-flex shrink-0 items-center gap-1.5 rounded border px-2.5 py-1 text-xs font-medium transition-colors ${
            props.isReviewed
              ? "border-[#7dc991] bg-[#183121] text-[#8be0a4]"
              : "border-[#3a3834] bg-[#1b1b19] text-[#ece8e0] hover:border-[#6e6a62]"
          }`}
        >
          <Check className="h-3.5 w-3.5" />
          {props.isReviewed ? "Reviewed" : "Mark reviewed"}
        </button>
      </div>
      <StoryIntentBody intent={story.intent} title={story.title} />
      <StoryCommitsDrawer commits={story.commits} />
    </section>
  );
}

function NavigatorSearchControls(props: {
  query: string;
  placeholder: string;
  expanded: boolean;
  showSearch: boolean;
  showExpand: boolean;
  onQueryChange: (value: string) => void;
  onToggleExpanded: () => void;
}) {
  return (
    <div className="flex items-center gap-1.5">
      {props.showSearch && (
        <div className="relative flex items-center">
          <Search className="pointer-events-none absolute left-2 h-3 w-3 text-[#6f6b64]" />
          <input
            type="text"
            value={props.query}
            onChange={(e) => props.onQueryChange(e.target.value)}
            placeholder={props.placeholder}
            aria-label={props.placeholder}
            className="h-6 w-36 rounded border border-[#2a2a27] bg-[#0e0e0d] pl-6 pr-5 font-mono text-[10px] text-[#ece8e0] placeholder-[#6f6b64] outline-none focus:border-[#57534e]"
          />
          {props.query && (
            <button
              type="button"
              onClick={() => props.onQueryChange("")}
              aria-label={`Clear ${props.placeholder}`}
              className="absolute right-1.5 text-[#78746c] hover:text-[#ece8e0]"
            >
              <X className="h-3 w-3" />
            </button>
          )}
        </div>
      )}
      {props.showExpand && (
        <button
          type="button"
          onClick={props.onToggleExpanded}
          className="inline-flex h-6 items-center gap-1 rounded border border-[#2a2a27] bg-[#161614] px-2 font-mono text-[10px] text-[#b4afa6] hover:border-[#4b4843] hover:text-[#ece8e0]"
        >
          {props.expanded ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
          {props.expanded ? "Compact" : "Expand"}
        </button>
      )}
    </div>
  );
}

function SymbolChip(props: {
  symbol: ReviewSymbolChange;
  active: boolean;
  onSelect: (sym: ReviewSymbolChange) => void;
}) {
  const { symbol } = props;
  const badge = DELTA_BADGE[symbol.change_kind];
  return (
    <button
      type="button"
      onClick={() => props.onSelect(symbol)}
      title={`${symbol.kind} ${symbol.name} (${symbol.file}:${symbol.line})`}
      className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 font-mono text-[11px] transition-colors ${
        props.active ? "border-[#ece8e0] bg-[#262623] text-white" : `${badge.cls} hover:brightness-110`
      }`}
    >
      <span>{badge.prefix}</span>
      <span className="font-medium">{symbol.name}</span>
      <span className="text-[10px] opacity-70">:{symbol.line}</span>
    </button>
  );
}

function ChangedSymbolsStrip(props: {
  symbols: ReviewSymbolChange[];
  activeSymbolId: string | null;
  onSelectSymbol: (sym: ReviewSymbolChange) => void;
}) {
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState(false);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) {
      return props.symbols;
    }
    return props.symbols.filter(
      (sym) => sym.name.toLowerCase().includes(q) || sym.file.toLowerCase().includes(q) || sym.kind.toLowerCase().includes(q),
    );
  }, [props.symbols, query]);

  if (props.symbols.length === 0) {
    return null;
  }

  return (
    <div className="shrink-0 border-b border-[#242421] bg-[#121211] px-4 py-2">
      <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">
          <Code2 className="h-3 w-3" />
          Changed symbols ({query.trim() ? `${filtered.length}/${props.symbols.length}` : props.symbols.length}) · click to jump to hunk
        </div>
        <NavigatorSearchControls
          query={query}
          placeholder="Filter symbols…"
          expanded={expanded}
          showSearch={props.symbols.length > 4}
          showExpand={props.symbols.length > 6}
          onQueryChange={setQuery}
          onToggleExpanded={() => setExpanded((v) => !v)}
        />
      </div>
      {filtered.length === 0 ? (
        <p className="py-1 font-mono text-[11px] text-[#78746c]">No symbols match &ldquo;{query.trim()}&rdquo;.</p>
      ) : (
        <div className={`flex flex-wrap gap-1.5 overflow-y-auto pr-1 ${expanded ? "max-h-56" : "max-h-[4.25rem]"}`}>
          {filtered.map((sym) => (
            <SymbolChip
              key={sym.id}
              symbol={sym}
              active={sym.id === props.activeSymbolId}
              onSelect={props.onSelectSymbol}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function FileChip(props: {
  file: ReviewFileSummary;
  active: boolean;
  done: boolean;
  onSelect: (relPath: string) => void;
  onToggleReviewed: (relPath: string, reviewed: boolean) => void;
}) {
  const { file, active, done } = props;
  const basename = file.path.split("/").pop() ?? file.path;
  return (
    <div
      className={`inline-flex items-center rounded border font-mono text-[11px] ${
        active
          ? "border-[#ece8e0] bg-[#20201d] text-[#ece8e0]"
          : "border-[#2a2a27] bg-[#161614] text-[#b4afa6] hover:border-[#4b4843]"
      }`}
    >
      <button
        type="button"
        onClick={() => props.onToggleReviewed(file.path, !done)}
        title={done ? "Mark file unreviewed" : "Mark file reviewed"}
        className={`px-1.5 py-1 ${done ? "text-[#7dc991]" : "text-[#57534e] hover:text-[#a8a29e]"}`}
      >
        <Check className="h-3 w-3" />
      </button>
      <button
        type="button"
        onClick={() => props.onSelect(file.path)}
        title={file.path}
        className="flex items-center gap-1.5 py-1 pr-2 text-left"
      >
        <span className="text-[10px] text-[#8d887f]">{file.status}</span>
        <span className={done ? "line-through opacity-70" : ""}>{basename}</span>
        {file.worktree_state && (
          <span className="rounded bg-[#282213] px-1 text-[9px] text-[#f2c97d]">
            {file.worktree_state.replace("_", " ")}
          </span>
        )}
        <span className="text-[10px] text-[#7dc991]">+{file.additions}</span>
        <span className="text-[10px] text-[#e58282]">-{file.deletions}</span>
      </button>
    </div>
  );
}

function FileStrip(props: {
  files: ReviewFileSummary[];
  selectedFilePath: string | null;
  reviewedFilePaths: Set<string>;
  onSelectFile: (relPath: string) => void;
  onToggleFileReviewed: (relPath: string, reviewed: boolean) => void;
}) {
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState(false);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) {
      return props.files;
    }
    return props.files.filter(
      (file) =>
        file.path.toLowerCase().includes(q) ||
        file.component_id.toLowerCase().includes(q) ||
        file.status.toLowerCase().includes(q),
    );
  }, [props.files, query]);

  const reviewedCount = props.files.filter((f) => props.reviewedFilePaths.has(f.path)).length;

  return (
    <div className="shrink-0 border-b border-[#242421] bg-[#111110] px-4 py-2">
      <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">
          <FileCode2 className="h-3 w-3" />
          Changed files ({query.trim() ? `${filtered.length}/${props.files.length} shown` : `${reviewedCount}/${props.files.length} reviewed`})
        </div>
        <NavigatorSearchControls
          query={query}
          placeholder="Filter files…"
          expanded={expanded}
          showSearch={props.files.length > 4}
          showExpand={props.files.length > 6}
          onQueryChange={setQuery}
          onToggleExpanded={() => setExpanded((v) => !v)}
        />
      </div>
      {filtered.length === 0 ? (
        <p className="py-1 font-mono text-[11px] text-[#78746c]">No files match &ldquo;{query.trim()}&rdquo;.</p>
      ) : (
        <div className={`flex flex-wrap items-center gap-1.5 overflow-y-auto pr-1 ${expanded ? "max-h-56" : "max-h-[4.25rem]"}`}>
          {filtered.map((file) => (
            <FileChip
              key={file.path}
              file={file}
              active={file.path === props.selectedFilePath}
              done={props.reviewedFilePaths.has(file.path)}
              onSelect={props.onSelectFile}
              onToggleReviewed={props.onToggleFileReviewed}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function DiffLineRow(props: { line: DiffLine }) {
  const { line } = props;
  const rowCls =
    line.kind === "add"
      ? "bg-[#12241a] text-[#a7ecc0]"
      : line.kind === "del"
        ? "bg-[#281416] text-[#f4a5a5]"
        : "text-[#d4cfc6]";
  const marker = line.kind === "add" ? "+" : line.kind === "del" ? "-" : " ";
  return (
    <tr className={rowCls}>
      <td className="w-11 select-none border-r border-[#242421] px-2 py-0.5 text-right text-[10px] text-[#78746c]">
        {line.old_line ?? ""}
      </td>
      <td className="w-11 select-none border-r border-[#242421] px-2 py-0.5 text-right text-[10px] text-[#78746c]">
        {line.new_line ?? ""}
      </td>
      <td className="w-5 select-none px-1.5 py-0.5 text-center font-semibold opacity-80">{marker}</td>
      <td className="whitespace-pre-wrap break-all pr-3 py-0.5">{line.text || " "}</td>
    </tr>
  );
}

function HunkBlock(props: { hunk: DiffHunk; highlighted: boolean; scrollNonce: number }) {
  const { hunk, highlighted, scrollNonce } = props;
  const blockRef = useCallback(
    (node: HTMLDivElement | null) => {
      if (node && highlighted) {
        node.scrollIntoView({ block: "start" });
      }
    },
    [highlighted, scrollNonce],
  );
  return (
    <div
      ref={blockRef}
      id={`review-hunk-${hunk.index}`}
      data-hunk-index={hunk.index}
      className={`scroll-mt-3 overflow-hidden rounded-lg border ${
        highlighted ? "border-[#e8b86d] ring-1 ring-[#e8b86d]/50" : "border-[#262623]"
      }`}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242421] bg-[#181816] px-3 py-1.5 font-mono text-[11px] text-[#a8a29e]">
        <span>{hunk.header}</span>
        {hunk.symbol_names.length > 0 && (
          <span className="text-[#e8d29c]">{hunk.symbol_names.join(" · ")}</span>
        )}
      </div>
      <div className="overflow-x-auto bg-[#0e0e0d]">
        <table className="w-full border-collapse font-mono text-[12px] leading-5">
          <tbody>
            {hunk.lines.map((line, i) => (
              <DiffLineRow key={`${hunk.index}-${i}`} line={line} />
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function ActiveFileDiffBody(props: {
  activeDiff: ReviewFileDiff;
  activeSymbol: ReviewSymbolChange | null;
  targetHunkIdx: number | null;
  scrollNonce: number;
  onOpenInMap: (componentId: string, filePath: string, symbolName?: string) => void;
}) {
  const { activeDiff, activeSymbol } = props;
  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0 font-mono text-xs text-[#ece8e0]">
          <span className="break-all">{activeDiff.path}</span>
          {activeDiff.old_path && (
            <span className="ml-2 text-[11px] text-[#8d887f]">(renamed from {activeDiff.old_path})</span>
          )}
        </div>
        <button
          type="button"
          onClick={() => props.onOpenInMap(activeDiff.component_id, activeDiff.path, activeSymbol?.name)}
          className="inline-flex items-center gap-1 rounded border border-[#2f2e2b] bg-[#171715] px-2 py-1 text-[11px] text-[#d6d2c9] hover:border-[#57534e]"
        >
          <ExternalLink className="h-3 w-3" />
          Open in Map
        </button>
      </div>

      {activeSymbol && (activeSymbol.before_signature || activeSymbol.after_signature) && (
        <div className="rounded border border-[#2e2d29] bg-[#151513] p-2.5 font-mono text-[11px]">
          <div className="mb-1 text-[10px] uppercase tracking-wider text-[#9c968c]">
            Focused symbol: {activeSymbol.name} ({activeSymbol.kind})
          </div>
          {activeSymbol.before_signature && (
            <div className="text-[#f09292]">- {activeSymbol.before_signature}</div>
          )}
          {activeSymbol.after_signature && (
            <div className="text-[#8be0a4]">+ {activeSymbol.after_signature}</div>
          )}
        </div>
      )}

      {activeDiff.is_binary ? (
        <div className="rounded border border-[#2a2a27] bg-[#151513] p-3 text-xs text-[#9c968c]">
          Binary file changed ({activeDiff.status}) — inline text diff unavailable.
        </div>
      ) : activeDiff.hunks.length === 0 ? (
        <div className="rounded border border-[#2a2a27] bg-[#151513] p-3 text-xs text-[#9c968c]">
          No text hunks (mode-only or empty file change).
        </div>
      ) : (
        activeDiff.hunks.map((hunk) => (
          <HunkBlock
            key={`${activeDiff.path}:${hunk.index}`}
            hunk={hunk}
            highlighted={props.targetHunkIdx === hunk.index}
            scrollNonce={props.scrollNonce}
          />
        ))
      )}

      {activeDiff.truncated && (
        <p className="rounded border border-[#4a3b1f] bg-[#1e180e] px-3 py-2 text-xs text-[#f0cb7e]">
          Diff output was bounded for responsiveness; inspect full file locally if needed.
        </p>
      )}
    </div>
  );
}

const CAPTURE_STATUS: Record<ReviewCaptureEvidence["revision_status"], { label: string; cls: string }> = {
  verified_for_revision: { label: "Real screenshot · verified for this revision", cls: "border-[#2a5437] bg-[#13261b] text-[#8be0a4]" },
  stale_blob: { label: "Real screenshot · stale, taken before these changes", cls: "border-[#5c4a1f] bg-[#241c0e] text-[#f0cb7e]" },
  unverified: { label: "Real screenshot · unverified, may not show these changes", cls: "border-[#5c4a1f] bg-[#241c0e] text-[#f0cb7e]" },
};

function CaptureShot({ capture }: { capture: ReviewCaptureEvidence }) {
  const url = useAssetUrl(capture.asset_path);
  const status = CAPTURE_STATUS[capture.revision_status];
  return (
    <figure className="min-w-0 rounded border border-[#2a2a27] bg-[#121211] p-2">
      <figcaption className="mb-1.5 flex flex-wrap items-center gap-1.5 text-[11px] text-[#d6d2c9]">
        <Camera className="h-3 w-3 shrink-0" />
        <span className="min-w-0 break-words">{capture.title}</span>
        <span className={`rounded border px-1.5 py-0.5 text-[10px] ${status.cls}`}>{status.label}</span>
      </figcaption>
      {url ? (
        <img src={url} alt={capture.title} className="max-h-64 max-w-full rounded border border-[#2a2a27] object-contain" />
      ) : (
        <p className="text-[11px] text-[#8d887f]">Loading screenshot…</p>
      )}
      <p className="mt-1 break-words text-[10px] text-[#8d887f]">{capture.route_or_command} · {capture.status_note}</p>
    </figure>
  );
}

function MockItem({ item, side, caption }: { item: UiItem; side: "before" | "after"; caption: boolean }) {
  const tint = item.moved
    ? "border-[#2a2a27] opacity-50"
    : side === "before"
      ? "border-[#7a3a3a] bg-[#2a1414]/60"
      : "border-[#2f6b45] bg-[#12291a]/60";
  const base = `min-w-0 break-words rounded border px-1.5 py-1 text-[11px] text-[#d6d2c9] ${tint}`;
  if (item.kind === "message") {
    return (
      <div className={`${base} flex items-start gap-1 border-dashed text-[#f0cb7e]`}>
        <AlertTriangle className="mt-0.5 h-3 w-3 shrink-0" />
        <span>{item.text}</span>
      </div>
    );
  }
  if (item.kind === "label") {
    return <div className={`${base} ${caption ? "text-[10px] uppercase tracking-wide text-[#a8a29e]" : ""}`}>{item.text}</div>;
  }
  const shape: Record<string, string> = {
    select: "h-6 rounded border border-[#57534e] px-1.5 text-right text-[10px] leading-6 text-[#8d887f]",
    textarea: "h-10 rounded border border-[#57534e]",
    input: "h-6 rounded border border-[#57534e]",
    switch: "h-4 w-8 rounded-full border border-[#57534e]",
    checkbox: "h-4 w-4 rounded-sm border border-[#57534e]",
    radio: "h-4 w-4 rounded-full border border-[#57534e]",
    date: "h-6 rounded border border-[#57534e]",
  };
  const control = item.control ?? "input";
  return (
    <div className={base} data-control={control}>
      {control === "button" ? (
        <span className="inline-block rounded bg-[#3a3935] px-2 py-0.5 text-[#ece8e0]">{item.text || "Button"}</span>
      ) : (
        <>
          <div className="mb-0.5 text-[10px] uppercase tracking-wide text-[#a8a29e]">{item.text || control}</div>
          <div className={shape[control] ?? shape.input}>{control === "select" ? "▾" : ""}</div>
        </>
      )}
    </div>
  );
}

function MockScreen(props: { items: UiItem[]; side: "before" | "after" }) {
  const captions = new Set(props.items.filter((i) => i.kind === "control").map((i) => i.text));
  const shown = props.items.filter((i) => i.kind !== "label" || !captions.has(i.text));
  const ordered = [...shown].sort((a, b) => a.line - b.line);
  return (
    <div className="min-w-0 flex-1 basis-56 rounded border border-dashed border-[#3a3935] bg-[#121211] p-2">
      <div className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">{props.side}</div>
      {ordered.length === 0 ? (
        <p className="text-[11px] text-[#78746c]">{props.side === "before" ? "Nothing visible removed" : "Nothing visible added"}</p>
      ) : (
        <div className="space-y-1">
          {ordered.map((item) => (
            <MockItem key={`${item.kind}|${item.control}|${item.text}`} item={item} side={props.side} caption={captions.has(item.text)} />
          ))}
        </div>
      )}
    </div>
  );
}

function UiImpactCard(props: { file: FileUiImpact; onJump: (path: string, hunk: number) => void }) {
  const { file } = props;
  const first = [...file.before, ...file.after].filter((i) => !i.moved).sort((a, b) => a.line - b.line)[0];
  return (
    <section className="space-y-2 rounded-lg border border-[#262623] bg-[#151513] p-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="min-w-0 break-words text-xs font-medium text-[#ece8e0]">{file.title}</h3>
        <button
          type="button"
          onClick={() => props.onJump(file.path, first.hunk)}
          className="max-w-full break-all rounded border border-[#2f2e2b] bg-[#171715] px-2 py-1 text-left font-mono text-[10px] text-[#d6d2c9] hover:border-[#57534e]"
        >
          {file.path} · hunk {first.hunk} · line {first.line} →
        </button>
      </div>
      <div className="flex flex-wrap gap-2">
        <MockScreen items={file.before} side="before" />
        <MockScreen items={file.after} side="after" />
      </div>
      <p className="text-[10px] text-[#8d887f]">
        Sketch inferred from changed source lines, not a screenshot.
        {file.partial ? " Only the changed hunks were read, so unchanged controls on this screen are not drawn." : ""} Dimmed items appear on both sides (moved or unchanged).
      </p>
    </section>
  );
}

function UiImpactPanel(props: {
  impact: ReturnType<typeof deriveUiImpact>;
  captures: ReviewCaptureEvidence[];
  onJump: (path: string, hunk: number) => void;
}) {
  const { impact } = props;
  return (
    <div className="space-y-3">
      {props.captures.length > 0 && (
        <div className="grid gap-2 [grid-template-columns:repeat(auto-fit,minmax(14rem,1fr))]">
          {props.captures.map((c) => (
            <CaptureShot key={c.id} capture={c} />
          ))}
        </div>
      )}
      {impact.files.length === 0 ? (
        <p className="rounded border border-[#2a2a27] bg-[#151513] p-3 text-xs text-[#9c968c]">
          No user-visible labels, controls or messages were found in the loaded changed hunks
          {impact.movedOnlyFiles > 0 ? ` (${impact.movedOnlyFiles} file${impact.movedOnlyFiles === 1 ? "" : "s"} only moved text)` : ""}.
        </p>
      ) : (
        impact.files.map((file) => <UiImpactCard key={file.path} file={file} onJump={props.onJump} />)
      )}
      {impact.omitted.length > 0 && (
        <p className="text-[11px] text-[#f0cb7e]">
          {impact.omitted.length} file{impact.omitted.length === 1 ? "" : "s"} omitted from this view and not analyzed.
        </p>
      )}
    </div>
  );
}

function headline(impact: ReturnType<typeof deriveUiImpact>): string | null {
  const file = impact.files[0];
  if (!file) {
    return null;
  }
  const changed = (items: UiItem[]) => items.filter((i) => !i.moved && i.kind !== "control" && i.text);
  const before = changed(file.before)[0];
  const after = changed(file.after)[0];
  if (before && after) {
    return `${before.text} → ${after.text}`;
  }
  return after ? `+ ${after.text}` : before ? `− ${before.text}` : null;
}

function StageViewSwitch(props: {
  view: "code" | "ui";
  impact: ReturnType<typeof deriveUiImpact>;
  onChange: (view: "code" | "ui") => void;
}) {
  const tab = (active: boolean) =>
    `inline-flex items-center gap-1.5 rounded border px-2.5 py-1 text-[11px] ${
      active ? "border-[#ece8e0] bg-[#20201d] text-[#ece8e0]" : "border-[#2a2a27] bg-[#161614] text-[#b4afa6] hover:border-[#4b4843]"
    }`;
  const preview = headline(props.impact);
  return (
    <div className="flex flex-wrap items-center gap-2">
      <button type="button" aria-pressed={props.view === "code"} onClick={() => props.onChange("code")} className={tab(props.view === "code")}>
        <Code2 className="h-3 w-3" />
        Code
      </button>
      <button type="button" aria-pressed={props.view === "ui"} onClick={() => props.onChange("ui")} className={tab(props.view === "ui")}>
        <Layout className="h-3 w-3" />
        UI changes ({props.impact.changeCount})
      </button>
      {props.view === "code" && (
        <span className="min-w-0 break-words text-[11px] text-[#9c968c]">
          {preview ? <>Preview (from source): <span className="text-[#e8d29c]">{preview}</span></> : "No visible UI text or controls changed in loaded hunks"}
        </span>
      )}
    </div>
  );
}

export function ReviewDiffStage(props: ReviewDiffStageProps) {
  const [scrollNonce, setScrollNonce] = useState(0);
  const [view, setView] = useState<"code" | "ui">("code");
  const [jump, setJump] = useState<{ path: string; hunk: number } | null>(null);
  const impact = useMemo(() => deriveUiImpact(props.detail, props.activeFileDiff), [props.detail, props.activeFileDiff]);
  const screenshots = useMemo(
    () => (props.detail?.captures ?? []).filter((c) => c.kind === "ui_screenshot" && c.asset_path),
    [props.detail],
  );
  const activeSymbol = props.detail?.changed_symbols.find((s) => s.id === props.activeSymbolId) ?? null;
  const isLoading = props.detailLoading || props.fileDiffLoading;
  const jumpTarget = jump && props.activeFileDiff?.path === jump.path ? jump.hunk : null;
  const targetHunkIdx =
    jumpTarget ??
    (props.activeFileDiff ? resolveTargetHunkIndex(props.activeFileDiff, props.highlightedHunkIdx, activeSymbol) : null);

  const handleJump = (path: string, hunk: number) => {
    setJump({ path, hunk });
    setView("code");
    setScrollNonce((n) => n + 1);
    if (props.activeFileDiff?.path !== path) {
      props.onSelectFile(path);
    }
  };

  const handleSelectFile = (relPath: string) => {
    setJump(null);
    props.onSelectFile(relPath);
  };

  const handleSelectSymbol = (sym: ReviewSymbolChange) => {
    setJump(null);
    props.onSelectSymbol(sym);
    setScrollNonce((n) => n + 1);
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto bg-[#0e0e0d] max-lg:min-h-[32rem] max-lg:shrink-0">
      <StoryIntentHeader
        key={`intent:${props.story.id}`}
        story={props.story}
        isReviewed={props.isStoryReviewed}
        onToggleReviewed={props.onToggleStoryReviewed}
      />

      {props.detail && (
        <ChangedSymbolsStrip
          key={`symbols:${props.story.id}`}
          symbols={props.detail.changed_symbols}
          activeSymbolId={props.activeSymbolId}
          onSelectSymbol={handleSelectSymbol}
        />
      )}

      <FileStrip
        key={`files:${props.story.id}`}
        files={props.story.files}
        selectedFilePath={props.selectedFilePath}
        reviewedFilePaths={props.reviewedFilePaths}
        onSelectFile={handleSelectFile}
        onToggleFileReviewed={props.onToggleFileReviewed}
      />

      <div className="shrink-0 border-b border-[#242421] bg-[#111110] px-4 py-2">
        <StageViewSwitch view={view} impact={impact} onChange={setView} />
      </div>

      <div className="min-h-[18rem] flex-1 overflow-y-auto p-4">
        {view === "ui" ? (
          <UiImpactPanel impact={impact} captures={screenshots} onJump={handleJump} />
        ) : isLoading ? (
          <div className="flex items-center gap-2 py-8 text-xs text-[#9c968c]">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading diff hunks and symbols…
          </div>
        ) : !props.activeFileDiff ? (
          <p className="py-6 text-xs text-[#8d887f]">Select a changed file above to inspect its inline before/after hunks.</p>
        ) : (
          <ActiveFileDiffBody
            activeDiff={props.activeFileDiff}
            activeSymbol={activeSymbol}
            targetHunkIdx={targetHunkIdx}
            scrollNonce={scrollNonce}
            onOpenInMap={props.onOpenInMap}
          />
        )}
      </div>
    </div>
  );
}
