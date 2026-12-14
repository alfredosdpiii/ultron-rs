import assert from "node:assert/strict";
import { test } from "node:test";
import { deriveUiImpact } from "./reviewUiImpact.ts";
import type { DiffHunk, ReviewFileDiff, ReviewStoryDetail } from "./reviewTypes.ts";

function hunk(index: number, del: string[], add: string[], symbol?: string): DiffHunk {
  let o = 10;
  let n = 10;
  return {
    index,
    header: `@@ ${index}`,
    old_start: 10,
    old_lines: del.length,
    new_start: 10,
    new_lines: add.length,
    symbol_names: symbol ? [symbol] : [],
    lines: [
      ...del.map((text) => ({ kind: "del" as const, old_line: o++, new_line: null, text })),
      ...add.map((text) => ({ kind: "add" as const, old_line: null, new_line: n++, text })),
    ],
  };
}

function diff(path: string, hunks: DiffHunk[], extra: Partial<ReviewFileDiff> = {}): ReviewFileDiff {
  return {
    path,
    old_path: null,
    status: "modified",
    additions: 0,
    deletions: 0,
    is_binary: false,
    truncated: false,
    worktree_state: null,
    component_id: "c",
    changed_symbols: [],
    hunks,
    effect_deltas: [],
    ...extra,
  };
}

function detail(diffs: ReviewFileDiff[], omitted: string[] = []): ReviewStoryDetail {
  return { file_diffs: diffs, omitted_file_paths: omitted } as ReviewStoryDetail;
}

test("renamed label and control caption appear as before/after with hunk and line links", () => {
  const file = diff("ui/pay.tsx", [
    hunk(
      2,
      ["<Label>Payment Method</Label>", "<Select value={v}>"],
      ["<FormLabel>Mode of Payment *</FormLabel>", "<Select value={v}>", '<SelectValue placeholder="Select payment method" />'],
      "PaymentCard",
    ),
  ]);
  const impact = deriveUiImpact(detail([file]), null);
  assert.equal(impact.files.length, 1);
  const [f] = impact.files;
  assert.ok(f.before.some((i) => i.text === "Payment Method" && !i.moved));
  assert.ok(f.after.some((i) => i.text === "Mode of Payment *" && i.line === 10 && i.hunk === 2));
  assert.ok(f.after.some((i) => i.kind === "control" && i.control === "select" && i.text === "Mode of Payment *"));
  assert.ok(f.after.some((i) => i.text === "Select payment method"));
  assert.match(f.title, /^PaymentCard · /);
  assert.equal(f.partial, true);
});

test("label present on both sides is moved, not a change", () => {
  const file = diff("ui/a.tsx", [hunk(0, ["<Label>Amount</Label>"], ["<Label>Amount</Label>", "<Label>Deposit To</Label>"])]);
  const [f] = deriveUiImpact(detail([file]), null).files;
  assert.equal(f.before[0].moved, true);
  assert.equal(f.after.find((i) => i.text === "Amount")?.moved, true);
  assert.equal(f.after.find((i) => i.text === "Deposit To")?.moved, false);
});

test("label removed in one file and added in another is moved across files", () => {
  const a = diff("ui/old.tsx", [hunk(0, ["<Label>Remaining</Label>"], [])]);
  const b = diff("ui/new.tsx", [hunk(0, [], ["<Label>Remaining</Label>"])]);
  const impact = deriveUiImpact(detail([a, b]), null);
  assert.equal(impact.files.length, 0);
  assert.equal(impact.movedOnlyFiles, 2);
  assert.equal(impact.changeCount, 0);
});

test("validation messages are found in non-markup source", () => {
  const file = diff("lib/store.ts", [hunk(0, [], ["  return { message: 'Select a payment method' }", "  import x from 'y'"])]);
  const [f] = deriveUiImpact(detail([file]), null).files;
  assert.deepEqual(
    f.after.map((i) => [i.kind, i.text]),
    [["message", "Select a payment method"]],
  );
});

test("tests, binaries, and hunkless files are excluded; omitted paths pass through", () => {
  const impact = deriveUiImpact(
    detail(
      [
        diff("tests/a.test.tsx", [hunk(0, [], ["<Label>Hidden</Label>"])]),
        diff("e2e/pay.spec.ts", [hunk(0, [], ["message: 'nope'"])]),
        diff("img.png", [], { is_binary: true }),
        diff("ui/empty.tsx", []),
      ],
      ["big/omitted.tsx"],
    ),
    null,
  );
  assert.equal(impact.files.length, 0);
  assert.deepEqual(impact.omitted, ["big/omitted.tsx"]);
});

test("active diff is merged without duplicating a path", () => {
  const file = diff("ui/a.tsx", [hunk(0, [], ["<Label>New</Label>"])]);
  const impact = deriveUiImpact(detail([file]), file);
  assert.equal(impact.files.length, 1);
  assert.equal(impact.changeCount, 1);
});

test("branch strings and bare JSX text and button caption are read", () => {
  const file = diff("ui/b.tsx", [
    hunk(0, [], ["<Button onClick={go}>", "  Save as Draft", "</Button>", "{done ? 'Save Changes' : 'Complete Visit'}"]),
  ]);
  const [f] = deriveUiImpact(detail([file]), null).files;
  assert.ok(f.after.some((i) => i.kind === "control" && i.control === "button" && i.text === "Save as Draft"));
  assert.ok(f.after.some((i) => i.text === "Save Changes"));
  assert.ok(f.after.some((i) => i.text === "Complete Visit"));
});

test("imports, generics and arrow return types are not mistaken for UI text", () => {
  const file = diff("ui/c.tsx", [
    hunk(0, [], ["  Dialog,", "  FormLabel,", "const f = async (): Promise<void> => {}", "type P = Array<Foo>", "<Label>Real</Label>"]),
  ]);
  const [f] = deriveUiImpact(detail([file]), null).files;
  assert.deepEqual(f.after.map((i) => i.text), ["Real"]);
});

test("added file is not partial; truncated is", () => {
  const added = diff("ui/n.tsx", [hunk(0, [], ["<Label>X1</Label>"])], { status: "added" });
  const cut = diff("ui/t.tsx", [hunk(0, [], ["<Label>Y1</Label>"])], { status: "added", truncated: true });
  const impact = deriveUiImpact(detail([added, cut]), null);
  assert.deepEqual(impact.files.map((f) => f.partial), [false, true]);
});

test("no detail yields an honest empty impact", () => {
  assert.deepEqual(deriveUiImpact(null, null), { files: [], omitted: [], movedOnlyFiles: 0, changeCount: 0 });
});
