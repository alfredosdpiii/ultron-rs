import type { ReviewFileDiff, ReviewStoryDetail } from "./reviewTypes";

export type UiItemKind = "label" | "control" | "message";

export interface UiItem {
  kind: UiItemKind;
  text: string;
  control: string | null;
  hunk: number;
  line: number;
  moved: boolean;
}

export interface FileUiImpact {
  path: string;
  title: string;
  status: string;
  before: UiItem[];
  after: UiItem[];
  partial: boolean;
}

export interface UiImpact {
  files: FileUiImpact[];
  omitted: string[];
  movedOnlyFiles: number;
  changeCount: number;
}

const TEST_PATH = /(^|\/)(tests?|__tests__|e2e|specs?|fixtures)\/|\.(test|spec)\.[a-z]+$|_test\.[a-z]+$/i;
const MARKUP_PATH = /\.(tsx|jsx|vue|svelte|html?|heex|erb|astro)$/i;
const CONTROL_TAG = /<(Input|Textarea|Select|Switch|Checkbox|RadioGroup|Button|DatePicker|input|select|textarea|button)\b/;
const ATTR_TEXT = /\b(?:placeholder|label|title|aria-label|alt)=(["'])(.+?)\1/g;
const MESSAGE_KEY = /\b\w*(?:[mM]essage|[eE]rror|[hH]int)\w*\s*[:=]\s*(["'`])([^"'`]*[A-Za-z][^"'`]*)\1/;
const LABEL_KEY = /\blabel\s*:\s*(["'`])([^"'`]*[A-Za-z][^"'`]*)\1/;
const TOAST_CALL = /\btoast\.\w+\(\s*(["'`])([^"'`]+)\1/;
const INLINE_TEXT = /<[A-Za-z][\w.]*(?:\s[^<>]*)?>([^<>{}=;]*[A-Za-z][^<>{}=;]*)<\//g;
const BARE_TEXT = /^[A-Z][A-Za-z0-9 ,.'&!?*:()/-]*[a-z][A-Za-z0-9 ,.'&!?*:()/-]*[^,\sA-Z]$/;
const IDENTIFIER_LIKE = /[a-z][A-Z]/;
const BRANCH_STRINGS = /^\{.*\?.*(["'])([^"']*[A-Za-z][^"']*)\1\s*:\s*(["'])([^"']*[A-Za-z][^"']*)\3\s*\}$/;

const CONTROL_TYPE: Record<string, string> = {
  input: "input",
  textarea: "textarea",
  select: "select",
  switch: "switch",
  checkbox: "checkbox",
  radiogroup: "radio",
  button: "button",
  datepicker: "date",
};

interface SideLine {
  text: string;
  hunk: number;
  line: number;
}

function collectLabels(text: string, markup: boolean): Array<{ kind: UiItemKind; text: string }> {
  const trimmed = text.trim();
  const found: Array<{ kind: UiItemKind; text: string }> = [];
  if (!trimmed || /^(\/\/|\/\*|\*|import |export type|type |interface )/.test(trimmed)) {
    return found;
  }
  const message = MESSAGE_KEY.exec(trimmed) ?? TOAST_CALL.exec(trimmed);
  if (message) {
    found.push({ kind: "message", text: message[2].trim() });
  }
  const labelKey = LABEL_KEY.exec(trimmed);
  if (labelKey) {
    found.push({ kind: "label", text: labelKey[2].trim() });
  }
  if (!markup) {
    return found;
  }
  for (const m of trimmed.matchAll(ATTR_TEXT)) {
    found.push({ kind: "label", text: m[2].trim() });
  }
  const branch = BRANCH_STRINGS.exec(trimmed);
  if (branch) {
    found.push({ kind: "label", text: branch[2].trim() }, { kind: "label", text: branch[4].trim() });
  }
  for (const m of trimmed.matchAll(INLINE_TEXT)) {
    found.push({ kind: "label", text: m[1].trim() });
  }
  if (!trimmed.includes("<") && BARE_TEXT.test(trimmed) && !IDENTIFIER_LIKE.test(trimmed)) {
    found.push({ kind: "label", text: trimmed });
  }
  return found;
}

function extractItems(lines: SideLine[], markup: boolean): UiItem[] {
  const items: UiItem[] = [];
  const seen = new Set<string>();
  const push = (kind: UiItemKind, text: string, control: string | null, at: SideLine) => {
    const key = `${kind}|${control ?? ""}|${text}`;
    if (!text || seen.has(key)) {
      return;
    }
    seen.add(key);
    items.push({ kind, text, control, hunk: at.hunk, line: at.line, moved: false });
  };
  let lastLabel = "";
  lines.forEach((at, i) => {
    const labels = collectLabels(at.text, markup);
    const tag = markup ? CONTROL_TAG.exec(at.text) : null;
    if (tag) {
      const control = CONTROL_TYPE[tag[1].toLowerCase()];
      const inline = labels.find((l) => l.kind === "label");
      const ahead =
        control === "button" && !inline
          ? lines.slice(i + 1, i + 7).flatMap((n) => collectLabels(n.text, markup)).find((l) => l.kind === "label")
          : undefined;
      const caption = control === "button" ? (inline ?? ahead)?.text ?? "" : lastLabel;
      push("control", caption, control, at);
    }
    for (const label of labels) {
      push(label.kind, label.text, null, at);
      if (label.kind === "label") {
        lastLabel = label.text;
      }
    }
  });
  return items;
}

function humanizePath(path: string): string {
  const base = (path.split("/").pop() ?? path).replace(/\.[^.]+$/, "");
  return base
    .split(/[-_.]+/)
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(" ");
}

function sideLines(diff: ReviewFileDiff, kind: "add" | "del"): SideLine[] {
  return diff.hunks.flatMap((hunk) =>
    hunk.lines
      .filter((l) => l.kind === kind)
      .map((l) => ({ text: l.text, hunk: hunk.index, line: (kind === "add" ? l.new_line : l.old_line) ?? 0 })),
  );
}

function itemKey(item: UiItem): string {
  return `${item.kind}|${item.control ?? ""}|${item.text}`;
}

function surfaceTitle(diff: ReviewFileDiff, items: UiItem[]): string {
  const first = items[0];
  const symbol = first ? diff.hunks.find((h) => h.index === first.hunk)?.symbol_names[0] : undefined;
  return symbol && symbol.length > 2 ? `${symbol} · ${humanizePath(diff.path)}` : humanizePath(diff.path);
}

export function deriveUiImpact(detail: ReviewStoryDetail | null, activeFileDiff: ReviewFileDiff | null): UiImpact {
  const diffs = new Map<string, ReviewFileDiff>();
  for (const diff of detail?.file_diffs ?? []) {
    diffs.set(diff.path, diff);
  }
  if (activeFileDiff) {
    diffs.set(activeFileDiff.path, activeFileDiff);
  }

  const analyzed = [...diffs.values()]
    .filter((diff) => !TEST_PATH.test(diff.path) && !diff.is_binary && diff.hunks.length > 0)
    .map((diff) => {
      const markup = MARKUP_PATH.test(diff.path);
      return { diff, before: extractItems(sideLines(diff, "del"), markup), after: extractItems(sideLines(diff, "add"), markup) };
    });

  const removed = new Set(analyzed.flatMap((a) => a.before.map(itemKey)));
  const added = new Set(analyzed.flatMap((a) => a.after.map(itemKey)));
  for (const entry of analyzed) {
    entry.before.forEach((item) => (item.moved = added.has(itemKey(item))));
    entry.after.forEach((item) => (item.moved = removed.has(itemKey(item))));
  }

  const files: FileUiImpact[] = [];
  let movedOnlyFiles = 0;
  let changeCount = 0;
  for (const { diff, before, after } of analyzed) {
    const changed = [...before, ...after].filter((item) => !item.moved);
    if (changed.length === 0) {
      movedOnlyFiles += before.length + after.length > 0 ? 1 : 0;
      continue;
    }
    changeCount += changed.length;
    files.push({
      path: diff.path,
      title: surfaceTitle(diff, changed),
      status: diff.status,
      before,
      after,
      partial: diff.truncated || (diff.status !== "added" && diff.status !== "removed"),
    });
  }

  return { files, omitted: detail?.omitted_file_paths ?? [], movedOnlyFiles, changeCount };
}
