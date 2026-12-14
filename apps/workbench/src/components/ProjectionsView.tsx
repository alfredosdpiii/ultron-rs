import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, CheckCircle2, Code2, GitCompareArrows, Pause, Play, RefreshCw, X } from "lucide-react";
import { loadProjectionComparison, readSourceFile } from "../api/tauri";
import type {
  DeltaStatus,
  FieldDiff,
  ProjectionComparison,
  ProjectionEntityDelta,
  ProjectionKind,
  ProjectionRelationDelta,
  ProjectionRuleVerdict,
  RelationDeltaStatus,
  RevisionDiff,
  WorkbenchSnapshot,
} from "../types";

interface ProjectionsViewProps {
  repoPath: string | undefined;
  snapshot: WorkbenchSnapshot;
  revisionDiff: RevisionDiff | null;
  onRunDiff?: (baseRev: string, headRev: string) => void;
}

interface QueryState {
  baseRev: string;
  headRev: string;
  loading: boolean;
  error: string | null;
  comparisons: ProjectionComparison[] | null;
}

const LENS_META: ReadonlyArray<{ kind: ProjectionKind; label: string }> = [
  { kind: "architecture", label: "Architecture" },
  { kind: "public_api", label: "Public API" },
  { kind: "ael_spec", label: "AEL Spec" },
  { kind: "state_and_flows", label: "State & Flows" },
  { kind: "ci_and_verify", label: "CI & Verify" },
];

const STAGE_PRESETS: ReadonlyArray<{ key: string; label: string; value: number }> = [
  { key: "1", label: "Before", value: 0 },
  { key: "2", label: "Diff", value: 50 },
  { key: "3", label: "After", value: 100 },
];

const ARROW_MARKERS: ReadonlyArray<{ id: string; fill: string }> = [
  { id: "arrow-neutral", fill: "#5c5952" },
  { id: "arrow-added", fill: "#4fc471" },
  { id: "arrow-removed", fill: "#f87171" },
];

const CARD_W = 248;
const CARD_H = 114;
const COL_GAP = 36;
const ROW_GAP = 74;
const PAD_X = 48;
const PAD_Y = 44;

const STATUS_STYLE: Record<
  DeltaStatus["type"],
  { border: string; tint: string; badge: string; text: string; dashed: boolean }
> = {
  unchanged: { border: "#2e2d29", tint: "#161614", badge: "", text: "#8d887f", dashed: false },
  added: { border: "#4fc471", tint: "#112217", badge: "⊕ Added", text: "#4fc471", dashed: false },
  removed: { border: "#f87171", tint: "#261314", badge: "⊖ Removed", text: "#f87171", dashed: true },
  modified: { border: "#fbbf24", tint: "#241d10", badge: "~ Modified", text: "#fbbf24", dashed: false },
  renamed: { border: "#a78bfa", tint: "#1d1629", badge: "↳ Renamed", text: "#a78bfa", dashed: false },
};

function useMountEffect(effect: () => void | (() => void)) {
  useEffect(effect, []);
}

function computeStage(progress: number) {
  return {
    showRemoved: progress <= 57,
    showAdded: progress >= 43,
    highlightRemoved: progress >= 6 && progress <= 57,
    highlightAdded: progress >= 43 && progress <= 92,
    settled: progress <= 5 || progress >= 93,
    addedOpacity: progress < 43 ? 0 : progress < 62 ? Math.min(1, (progress - 40) / 20) : 1,
    removedOpacity: progress > 57 ? 0 : progress > 38 && progress !== 50 ? Math.max(0.45, (58 - progress) / 20) : 1,
  };
}

function resolveEntityPresentation(status: DeltaStatus, progress: number) {
  const stage = computeStage(progress);
  if (status.type === "removed") {
    return { visible: stage.showRemoved, opacity: stage.removedOpacity, style: stage.highlightRemoved ? STATUS_STYLE.removed : STATUS_STYLE.unchanged, showBadge: stage.highlightRemoved };
  }
  if (status.type === "added") {
    return { visible: stage.showAdded, opacity: stage.addedOpacity, style: stage.highlightAdded ? STATUS_STYLE.added : STATUS_STYLE.unchanged, showBadge: stage.highlightAdded };
  }
  if (status.type === "modified" || status.type === "renamed") {
    return { visible: true, opacity: 1, style: stage.settled ? STATUS_STYLE.unchanged : STATUS_STYLE[status.type], showBadge: !stage.settled };
  }
  return { visible: true, opacity: 1, style: STATUS_STYLE.unchanged, showBadge: false };
}

function resolveRelationPresentation(status: RelationDeltaStatus, progress: number) {
  const stage = computeStage(progress);
  if (status === "removed") {
    return { visible: stage.showRemoved, stroke: stage.highlightRemoved ? "#f87171" : "#5c5952", dashed: stage.highlightRemoved, opacity: stage.removedOpacity, marker: stage.highlightRemoved ? "arrow-removed" : "arrow-neutral" };
  }
  if (status === "added") {
    return { visible: stage.showAdded, stroke: stage.highlightAdded ? "#4fc471" : "#5c5952", dashed: false, opacity: stage.addedOpacity, marker: stage.highlightAdded ? "arrow-added" : "arrow-neutral" };
  }
  return { visible: true, stroke: "#4c4943", dashed: false, opacity: 0.85, marker: "arrow-neutral" };
}

function groupEntities(entities: ProjectionEntityDelta[]) {
  const grouped = new Map<string, ProjectionEntityDelta[]>();
  for (const entity of entities) {
    const key = entity.group || "Ungrouped";
    const list = grouped.get(key) ?? [];
    list.push(entity);
    grouped.set(key, list);
  }
  return Array.from(grouped.entries()).sort(([a], [b]) => a.localeCompare(b));
}

function computePinnedLayout(entities: ProjectionEntityDelta[]) {
  const groups = groupEntities(entities);
  const maxCols = Math.max(1, ...groups.map(([, items]) => items.length));
  const canvasWidth = Math.max(760, PAD_X * 2 + maxCols * CARD_W + (maxCols - 1) * COL_GAP);
  const positions = new Map<string, { x: number; y: number }>();
  const bands = groups.map(([group, items], rowIdx) => {
    const y = PAD_Y + rowIdx * (CARD_H + ROW_GAP);
    const startX = Math.max(PAD_X, Math.round((canvasWidth - (items.length * CARD_W + (items.length - 1) * COL_GAP)) / 2));
    items.forEach((item, colIdx) => positions.set(item.id, { x: startX + colIdx * (CARD_W + COL_GAP), y }));
    return { group, y };
  });
  return { positions, bands, canvasWidth, canvasHeight: Math.max(420, PAD_Y * 2 + groups.length * CARD_H + Math.max(0, groups.length - 1) * ROW_GAP) };
}

function buildEdgePath(from: { x: number; y: number }, to: { x: number; y: number }) {
  const sx = from.x + CARD_W / 2;
  const sy = from.y + CARD_H;
  const tx = to.x + CARD_W / 2;
  const ty = to.y;
  const midY = sy + Math.round((ty - sy) / 2);
  return Math.abs(sx - tx) < 4 ? `M ${sx} ${sy} L ${tx} ${ty}` : `M ${sx} ${sy} C ${sx} ${midY}, ${tx} ${midY}, ${tx} ${ty}`;
}

function stageLabel(progress: number) {
  if (progress <= 5) return "Before";
  if (progress <= 42) return "Removing";
  if (progress <= 57) return "Diff";
  if (progress <= 92) return "Adding";
  return "After";
}

function LensPill(props: { label: string; active: boolean; summary: ProjectionComparison["summary"] | undefined; onSelect: () => void }) {
  const sum = props.summary;
  const modified = (sum?.modified ?? 0) + (sum?.renamed ?? 0);
  return (
    <button
      type="button"
      onClick={props.onSelect}
      className={`flex items-center gap-1.5 rounded border px-2.5 py-1 text-xs transition-colors ${
        props.active ? "border-[#ece8e0] bg-[#ece8e0] font-medium text-[#111110]" : "border-[#2a2a27] bg-[#161614] text-[#b8b3a8] hover:border-[#4b4843] hover:text-[#ece8e0]"
      }`}
    >
      <span>{props.label}</span>
      {sum && (sum.added > 0 || sum.removed > 0 || modified > 0) && (
        <span className="flex items-center gap-1 font-mono text-[10px]">
          {sum.added > 0 && <span className={props.active ? "text-[#166534]" : "text-[#4fc471]"}>+{sum.added}</span>}
          {sum.removed > 0 && <span className={props.active ? "text-[#991b1b]" : "text-[#f87171]"}>-{sum.removed}</span>}
          {modified > 0 && <span className={props.active ? "text-[#92400e]" : "text-[#fbbf24]"}>~{modified}</span>}
        </span>
      )}
    </button>
  );
}

function ProjectionHeader(props: {
  comparisons: ProjectionComparison[];
  activeKind: ProjectionKind;
  baseRev: string;
  headRev: string;
  loading: boolean;
  onSelectKind: (kind: ProjectionKind) => void;
  onBaseChange: (val: string) => void;
  onHeadChange: (val: string) => void;
  onCompare: () => void;
}) {
  const byKind = new Map(props.comparisons.map((c) => [c.kind, c]));
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#252522] bg-[#121211] px-4 py-2.5">
      <div className="flex flex-wrap items-center gap-1.5">
        {LENS_META.map((lens) => (
          <LensPill key={lens.kind} label={lens.label} active={props.activeKind === lens.kind} summary={byKind.get(lens.kind)?.summary} onSelect={() => props.onSelectKind(lens.kind)} />
        ))}
      </div>
      <form onSubmit={(e) => { e.preventDefault(); props.onCompare(); }} className="flex items-center gap-1.5">
        <GitCompareArrows className="h-3.5 w-3.5 text-[#8d887f]" />
        <input value={props.baseRev} onChange={(e) => props.onBaseChange(e.target.value)} className="w-24 rounded border border-[#2c2b28] bg-[#151513] px-2 py-1 font-mono text-xs text-[#ece8e0] outline-none focus:border-[#57534e]" placeholder="HEAD~1" />
        <span className="font-mono text-xs text-[#6f6b64]">..</span>
        <input value={props.headRev} onChange={(e) => props.onHeadChange(e.target.value)} className="w-24 rounded border border-[#2c2b28] bg-[#151513] px-2 py-1 font-mono text-xs text-[#ece8e0] outline-none focus:border-[#57534e]" placeholder="HEAD" />
        <button type="submit" disabled={props.loading} className="flex items-center gap-1.5 rounded border border-[#3a3834] bg-[#ece8e0] px-2.5 py-1 text-xs font-medium text-[#111110] hover:bg-white disabled:opacity-50">
          <RefreshCw className={`h-3 w-3 ${props.loading ? "animate-spin" : ""}`} />
          {props.loading ? "Comparing…" : "Compare"}
        </button>
      </form>
    </div>
  );
}

function RuleVerdictsStrip(props: { rules: ProjectionRuleVerdict[] }) {
  if (props.rules.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-2 border-b border-[#222220] bg-[#111110] px-4 py-1.5">
      <span className="font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">Rules</span>
      {props.rules.map((rule) => (
        <div
          key={rule.rule_id}
          title={rule.message}
          className={`flex items-center gap-1.5 rounded border px-2 py-0.5 text-[11px] ${
            rule.passed ? "border-[#1f3b2a] bg-[#101c15] text-[#7dc991]" : "border-[#4b2323] bg-[#211212] text-[#f87171]"
          }`}
        >
          {rule.passed ? <CheckCircle2 className="h-3 w-3" /> : <AlertTriangle className="h-3 w-3" />}
          <span>{rule.title}</span>
          {rule.affected_ids.length > 0 && <span className="rounded bg-black/30 px-1 font-mono text-[10px]">{rule.affected_ids.length}</span>}
        </div>
      ))}
    </div>
  );
}

function TemporalToolbar(props: { progress: number; playing: boolean; summary: ProjectionComparison["summary"] | null; onSetProgress: (value: number) => void; onTogglePlay: () => void }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#222220] bg-[#131312] px-4 py-2 text-xs">
      <div className="flex items-center gap-2">
        <div className="flex rounded border border-[#2a2a27] bg-[#0e0e0d] p-0.5">
          {STAGE_PRESETS.map((preset) => (
            <button
              key={preset.key}
              type="button"
              onClick={() => props.onSetProgress(preset.value)}
              className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
                Math.abs(props.progress - preset.value) <= 5 ? "bg-[#ece8e0] font-medium text-[#111110]" : "text-[#8d887f] hover:text-[#ece8e0]"
              }`}
            >
              <span className="mr-1 font-mono opacity-60">[{preset.key}]</span>
              {preset.label}
            </button>
          ))}
        </div>
        <button type="button" onClick={props.onTogglePlay} className="flex items-center gap-1 rounded border border-[#2e2d29] bg-[#181816] px-2.5 py-1 text-[11px] text-[#ece8e0] hover:border-[#4b4843]" title="Play or pause staged transition (Space)">
          {props.playing ? <Pause className="h-3 w-3" /> : <Play className="h-3 w-3" />}
          {props.playing ? "Pause" : "Play"}
        </button>
        <input type="range" min={0} max={100} value={Math.round(props.progress)} onChange={(e) => props.onSetProgress(Number(e.target.value))} className="h-1.5 w-36 cursor-pointer accent-[#ece8e0]" aria-label="Projection diff transition scrubber" />
        <span className="w-16 font-mono text-[10px] uppercase text-[#8d887f]">{stageLabel(props.progress)}</span>
      </div>
      {props.summary && (
        <div className="flex items-center gap-2.5 font-mono text-[11px] text-[#8d887f]">
          <span className="text-[#4fc471]">+{props.summary.added} added</span>
          <span className="text-[#f87171]">-{props.summary.removed} removed</span>
          <span className="text-[#fbbf24]">~{props.summary.modified} modified</span>
          <span className="text-[#a78bfa]">↳{props.summary.renamed} renamed</span>
          <span>{props.summary.unchanged} anchored</span>
        </div>
      )}
    </div>
  );
}

function CardDiffPreview(props: { diffs: FieldDiff[] }) {
  return (
    <div className="mt-1.5 space-y-0.5 border-t border-white/5 pt-1 font-mono text-[10px]">
      {props.diffs.slice(0, 2).map((diff) => (
        <div key={diff.field} className="truncate text-[#d6d2c9]">
          <span className="text-[#8d887f]">{diff.field}: </span>
          <span className="text-[#f87171]">{diff.before ?? "∅"}</span>
          <span className="text-[#6f6b64]"> → </span>
          <span className="text-[#4fc471]">{diff.after ?? "∅"}</span>
        </div>
      ))}
    </div>
  );
}

function EntityCard(props: { entity: ProjectionEntityDelta; pos: { x: number; y: number }; progress: number; selected: boolean; onSelect: () => void }) {
  const vis = resolveEntityPresentation(props.entity.status, props.progress);
  if (!vis.visible) return null;
  const payload = props.entity.after ?? props.entity.before;
  return (
    <button
      type="button"
      onClick={props.onSelect}
      style={{ left: props.pos.x, top: props.pos.y, width: CARD_W, minHeight: CARD_H, borderColor: props.selected ? "#ece8e0" : vis.style.border, backgroundColor: vis.style.tint, borderStyle: vis.style.dashed ? "dashed" : "solid", opacity: vis.opacity }}
      className="absolute flex flex-col justify-between overflow-hidden rounded-md border text-left shadow-sm transition-all duration-200 hover:brightness-110"
    >
      <div className="p-2.5">
        <div className="flex items-center justify-between gap-2">
          <span className="truncate font-mono text-[10px] text-[#8d887f]">{payload?.properties.interface ?? payload?.kind ?? props.entity.kind}</span>
          {payload?.properties.lifetime && (
            <span className="shrink-0 rounded border border-[#2e2d29] bg-[#1e1e1c] px-1.5 py-0.5 font-mono text-[9px] text-[#c7c2b8]">
              {payload.properties.lifetime}
            </span>
          )}
        </div>
        <div className="mt-1 truncate font-mono text-xs font-semibold text-[#ece8e0]">{props.entity.label}</div>
        {props.entity.what_changed.length > 0 && vis.showBadge && <CardDiffPreview diffs={props.entity.what_changed} />}
      </div>
      {vis.showBadge && vis.style.badge && (
        <div style={{ color: vis.style.text, borderColor: vis.style.border }} className="border-t border-dashed bg-black/25 px-2.5 py-1 text-center font-mono text-[10px] font-medium">
          {vis.style.badge}
        </div>
      )}
    </button>
  );
}

function EdgeItem(props: { rel: ProjectionRelationDelta; from: { x: number; y: number }; to: { x: number; y: number }; progress: number }) {
  const vis = resolveRelationPresentation(props.rel.status, props.progress);
  if (!vis.visible) return null;
  return (
    <g opacity={vis.opacity}>
      <circle cx={props.from.x + CARD_W / 2} cy={props.from.y + CARD_H} r={3} fill={vis.stroke} />
      <path d={buildEdgePath(props.from, props.to)} fill="none" stroke={vis.stroke} strokeWidth={vis.dashed ? 2 : 1.5} strokeDasharray={vis.dashed ? "6 4" : undefined} markerEnd={`url(#${vis.marker})`} />
    </g>
  );
}

function EdgeLayer(props: { width: number; height: number; relations: ProjectionRelationDelta[]; positions: Map<string, { x: number; y: number }>; progress: number }) {
  return (
    <svg width={props.width} height={props.height} className="pointer-events-none absolute inset-0">
      <defs>
        {ARROW_MARKERS.map((m) => (
          <marker key={m.id} id={m.id} viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto">
            <path d="M 0 1 L 10 5 L 0 9 z" fill={m.fill} />
          </marker>
        ))}
      </defs>
      {props.relations.map((rel) => {
        const from = props.positions.get(rel.source);
        const to = props.positions.get(rel.target);
        return from && to ? <EdgeItem key={rel.id} rel={rel} from={from} to={to} progress={props.progress} /> : null;
      })}
    </svg>
  );
}

function ProjectionCanvas(props: { comparison: ProjectionComparison; progress: number; selectedId: string | null; onSelectEntity: (id: string) => void }) {
  const layout = useMemo(() => computePinnedLayout(props.comparison.entities), [props.comparison.entities]);
  if (props.comparison.entities.length === 0) {
    return (
      <div className="flex h-full items-center justify-center bg-[#0b0b0d] p-8 text-xs text-[#8d887f]">
        No entities in <span className="mx-1 font-mono text-[#ece8e0]">{props.comparison.title}</span> for{" "}
        <span className="mx-1 font-mono text-[#ece8e0]">{props.comparison.base_rev}..{props.comparison.head_rev}</span>.
      </div>
    );
  }
  return (
    <div className="relative h-full w-full overflow-auto bg-[#0b0b0d]" style={{ backgroundImage: "radial-gradient(#242422 1px, transparent 1px)", backgroundSize: "20px 20px" }}>
      <div className="relative" style={{ width: layout.canvasWidth, height: layout.canvasHeight }}>
        {layout.bands.map((band) => (
          <div key={band.group} style={{ top: band.y - 22 }} className="pointer-events-none absolute left-4 font-mono text-[10px] uppercase tracking-wider text-[#6f6b64]">
            {band.group}
          </div>
        ))}
        <EdgeLayer width={layout.canvasWidth} height={layout.canvasHeight} relations={props.comparison.relations} positions={layout.positions} progress={props.progress} />
        {props.comparison.entities.map((entity) => {
          const pos = layout.positions.get(entity.id);
          return pos ? <EntityCard key={entity.id} entity={entity} pos={pos} progress={props.progress} selected={props.selectedId === entity.id} onSelect={() => props.onSelectEntity(entity.id)} /> : null;
        })}
      </div>
    </div>
  );
}

function InspectorFields(props: { entity: ProjectionEntityDelta; relations: ProjectionRelationDelta[] }) {
  const payload = props.entity.after ?? props.entity.before;
  const incident = props.relations.filter((r) => r.source === props.entity.id || r.target === props.entity.id);
  return (
    <>
      {props.entity.status.type === "renamed" && (
        <div className="rounded border border-[#4c3a75] bg-[#1d1629] p-2 font-mono text-[11px] text-[#c4b5fd]">
          Renamed from <span className="font-semibold">{props.entity.status.previous_id}</span>
        </div>
      )}
      {props.entity.what_changed.length > 0 && (
        <div>
          <div className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">Field Changes</div>
          <div className="space-y-1.5">
            {props.entity.what_changed.map((diff) => (
              <div key={diff.field} className="rounded border border-[#2a2a27] bg-[#171715] p-2 font-mono text-[11px]">
                <div className="text-[#9c968c]">{diff.field}</div>
                <div className="mt-1 text-[#f87171]">- {diff.before ?? "∅"}</div>
                <div className="text-[#4fc471]">+ {diff.after ?? "∅"}</div>
              </div>
            ))}
          </div>
        </div>
      )}
      {payload && Object.keys(payload.properties).length > 0 && (
        <div>
          <div className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">Properties</div>
          <div className="divide-y divide-[#222220] rounded border border-[#2a2a27] bg-[#171715]">
            {Object.entries(payload.properties).map(([key, val]) => (
              <div key={key} className="flex justify-between gap-2 px-2 py-1 font-mono text-[11px]">
                <span className="text-[#8d887f]">{key}</span>
                <span className="truncate text-[#ece8e0]">{val}</span>
              </div>
            ))}
          </div>
        </div>
      )}
      {incident.length > 0 && (
        <div>
          <div className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[#8d887f]">Relations ({incident.length})</div>
          <div className="space-y-1">
            {incident.map((rel) => (
              <div key={rel.id} className="flex items-center justify-between rounded border border-[#252522] bg-[#161614] px-2 py-1 font-mono text-[10px]">
                <span className="truncate text-[#c7c2b8]">{rel.source} → {rel.target}</span>
                <span className={rel.status === "added" ? "text-[#4fc471]" : rel.status === "removed" ? "text-[#f87171]" : "text-[#8d887f]"}>{rel.status}</span>
              </div>
            ))}
          </div>
        </div>
      )}
    </>
  );
}

function EntityInspector(props: { repoPath: string | undefined; entity: ProjectionEntityDelta; relations: ProjectionRelationDelta[]; onClose: () => void }) {
  const [source, setSource] = useState<{ text: string | null; error: string | null }>({ text: null, error: null });
  const payload = props.entity.after ?? props.entity.before;
  const style = STATUS_STYLE[props.entity.status.type];
  const handleLoadSource = async () => {
    if (!payload?.file) return;
    try {
      setSource({ text: await readSourceFile(props.repoPath, payload.file), error: null });
    } catch (err: unknown) {
      setSource({ text: null, error: err instanceof Error ? err.message : String(err) });
    }
  };
  return (
    <aside className="flex w-88 shrink-0 flex-col border-l border-[#252522] bg-[#131312] text-xs">
      <div className="flex items-start justify-between gap-2 border-b border-[#252522] p-3">
        <div className="min-w-0">
          <div className="flex items-center gap-1.5">
            <span style={{ color: style.text }} className="font-mono text-[10px] uppercase">{props.entity.status.type}</span>
            <span className="font-mono text-[10px] text-[#6f6b64]">· {props.entity.group}</span>
          </div>
          <div className="mt-0.5 truncate font-mono text-sm font-semibold text-[#ece8e0]">{props.entity.label}</div>
          <div className="truncate font-mono text-[10px] text-[#8d887f]">{props.entity.id}</div>
        </div>
        <button type="button" onClick={props.onClose} className="rounded p-1 text-[#8d887f] hover:text-[#ece8e0]">
          <X className="h-3.5 w-3.5" />
        </button>
      </div>
      <div className="flex-1 space-y-4 overflow-y-auto p-3">
        <InspectorFields entity={props.entity} relations={props.relations} />
        {payload?.file && (
          <div>
            <button type="button" onClick={() => void handleLoadSource()} className="flex w-full items-center justify-center gap-1.5 rounded border border-[#32312d] bg-[#1a1a18] px-2.5 py-1.5 font-mono text-[11px] text-[#ece8e0] hover:border-[#57534e]">
              <Code2 className="h-3.5 w-3.5" />
              View {payload.file}{payload.line ? `:${payload.line}` : ""}
            </button>
            {source.error && <div className="mt-1.5 text-[11px] text-[#f87171]">{source.error}</div>}
            {source.text !== null && (
              <pre className="mt-2 max-h-64 overflow-auto rounded border border-[#2a2a27] bg-[#0e0e0d] p-2 font-mono text-[10px] text-[#d6d2c9]">{source.text.slice(0, 4000)}</pre>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}

function attachTimelineKeys(onPreset: (v: number) => void, onToggle: () => void) {
  const onKeyDown = (event: KeyboardEvent) => {
    const tag = (event.target as HTMLElement | null)?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    const preset = STAGE_PRESETS.find((item) => item.key === event.key);
    if (preset) onPreset(preset.value);
    else if (event.key === " ") {
      event.preventDefault();
      onToggle();
    }
  };
  window.addEventListener("keydown", onKeyDown);
  return () => window.removeEventListener("keydown", onKeyDown);
}

function useTimelineControls() {
  const [timeline, setTimeline] = useState({ progress: 50, playing: false });
  const stateRef = useRef({ raf: null as number | null, playing: false });

  const stop = () => {
    stateRef.current.playing = false;
    if (stateRef.current.raf !== null) {
      cancelAnimationFrame(stateRef.current.raf);
      stateRef.current.raf = null;
    }
  };

  const setProgress = (value: number) => {
    stop();
    setTimeline({ progress: value, playing: false });
  };

  const togglePlay = () => {
    if (stateRef.current.playing) {
      stop();
      setTimeline((prev) => ({ ...prev, playing: false }));
      return;
    }
    stateRef.current.playing = true;
    setTimeline((prev) => ({ ...prev, playing: true }));
    let lastTs = performance.now();
    const tick = (now: number) => {
      if (!stateRef.current.playing) return;
      const delta = ((now - lastTs) / 1000) * 22;
      lastTs = now;
      setTimeline((prev) => ({ progress: prev.progress + delta >= 100 ? 0 : prev.progress + delta, playing: true }));
      stateRef.current.raf = requestAnimationFrame(tick);
    };
    stateRef.current.raf = requestAnimationFrame(tick);
  };

  useMountEffect(() => {
    const detach = attachTimelineKeys(setProgress, togglePlay);
    return () => {
      detach();
      stop();
    };
  });

  return { progress: timeline.progress, playing: timeline.playing, setProgress, togglePlay };
}

function selectActiveData(comparisons: ProjectionComparison[], kind: ProjectionKind, selectedId: string | null) {
  const active = comparisons.find((c) => c.kind === kind) ?? comparisons[0] ?? null;
  const entity = active?.entities.find((e) => e.id === selectedId) ?? null;
  return { active, entity };
}

export function ProjectionsView(props: ProjectionsViewProps) {
  const [query, setQuery] = useState<QueryState>({
    baseRev: props.revisionDiff?.base_rev ?? "HEAD~1",
    headRev: props.revisionDiff?.head_rev ?? "HEAD",
    loading: false,
    error: null,
    comparisons: null,
  });
  const [view, setView] = useState<{ kind: ProjectionKind; selectedId: string | null }>({ kind: "architecture", selectedId: null });
  const timeline = useTimelineControls();

  const runCompare = async (base: string, head: string, syncParent: boolean) => {
    setQuery((prev) => ({ ...prev, loading: true, error: null }));
    try {
      const result = await loadProjectionComparison(props.repoPath, base, head);
      setQuery((prev) => ({ ...prev, loading: false, comparisons: result }));
      setView((prev) => ({ ...prev, selectedId: null }));
      if (syncParent) props.onRunDiff?.(base, head);
    } catch (err: unknown) {
      setQuery((prev) => ({ ...prev, loading: false, error: err instanceof Error ? err.message : String(err) }));
    }
  };

  useMountEffect(() => {
    if (!props.revisionDiff?.projections?.length) void runCompare(query.baseRev, query.headRev, false);
  });

  const comparisons = query.comparisons ?? props.revisionDiff?.projections ?? [];
  const { active, entity } = selectActiveData(comparisons, view.kind, view.selectedId);

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col bg-[#0e0e0d]">
      <ProjectionHeader
        comparisons={comparisons}
        activeKind={view.kind}
        baseRev={query.baseRev}
        headRev={query.headRev}
        loading={query.loading}
        onSelectKind={(kind) => setView({ kind, selectedId: null })}
        onBaseChange={(baseRev) => setQuery((prev) => ({ ...prev, baseRev }))}
        onHeadChange={(headRev) => setQuery((prev) => ({ ...prev, headRev }))}
        onCompare={() => void runCompare(query.baseRev, query.headRev, true)}
      />
      <TemporalToolbar progress={timeline.progress} playing={timeline.playing} summary={active?.summary ?? null} onSetProgress={timeline.setProgress} onTogglePlay={timeline.togglePlay} />
      {active && <RuleVerdictsStrip rules={active.rules} />}
      {query.error && (
        <div className="border-b border-[#4b2323] bg-[#211212] px-4 py-2 text-xs text-[#f87171]">
          Projection diff failed for {props.snapshot.repo_name}: {query.error}
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        <div className="min-w-0 flex-1">
          {active ? (
            <ProjectionCanvas comparison={active} progress={timeline.progress} selectedId={view.selectedId} onSelectEntity={(selectedId) => setView((prev) => ({ ...prev, selectedId }))} />
          ) : (
            <div className="flex h-full items-center justify-center font-mono text-xs text-[#8d887f]">
              {query.loading ? "Extracting multi-lens projections…" : "Click Compare to inspect projection deltas."}
            </div>
          )}
        </div>
        {entity && active && <EntityInspector key={entity.id} repoPath={props.repoPath} entity={entity} relations={active.relations} onClose={() => setView((prev) => ({ ...prev, selectedId: null }))} />}
      </div>
    </div>
  );
}
