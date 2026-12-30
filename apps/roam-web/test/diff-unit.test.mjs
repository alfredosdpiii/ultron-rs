import assert from "node:assert/strict";
import test from "node:test";
import { buildHandoffIdempotencyKey, countAnchorStatuses, formatReviewSummary, remapAnchor } from "../src/diff/anchors.ts";
import { detectLanguage, highlightLine } from "../src/diff/highlight.ts";
import { flattenFileDiff, hashLineContent, parseHunkHeader, parseUnifiedDiff } from "../src/diff/patch.ts";
import { computeDiffWindow } from "../src/diff/virtualizer.ts";

test("parseUnifiedDiff handles renames, binary, whitespace-only, and huge-patch truncation", () => {
	const sample = [
		"diff --git a/old.ts b/new.ts",
		"similarity index 92%",
		"rename from old.ts",
		"rename to new.ts",
		"--- a/old.ts",
		"+++ b/new.ts",
		"@@ -1,2 +1,2 @@",
		"-const a = 1;",
		"+const a = 2;",
		" export { a };",
		"diff --git a/logo.png b/logo.png",
		"Binary files a/logo.png and b/logo.png differ",
		"diff --git a/ws.rs b/ws.rs",
		"--- a/ws.rs",
		"+++ b/ws.rs",
		"@@ -1,1 +1,1 @@",
		"-    let x = 1;",
		"+        let x = 1;",
	].join("\n");

	const parsed = parseUnifiedDiff(sample, "rev-1");
	assert.equal(parsed.length, 3);
	assert.equal(parsed[0].status, "renamed");
	assert.equal(parsed[0].oldPath, "old.ts");
	assert.equal(parsed[0].path, "new.ts");
	assert.equal(parsed[0].hunks[0].lines.length, 3);
	assert.equal(parsed[1].isBinary, true);
	assert.equal(parsed[2].isWhitespaceOnly, true);

	const hugeRaw = ["diff --git a/big.ts b/big.ts", "@@ -0,0 +1,200 @@", ...Array.from({ length: 200 }, (_, i) => `+const row_${i} = ${i};`)].join("\n");
	const trunc = parseUnifiedDiff(hugeRaw, "working", 256, 25);
	assert.equal(trunc[0].truncated, true);
	assert.ok(trunc[0].truncationReason);
	assert.ok(parseHunkHeader("@@ -10,4 +12,6 @@ fn foo()"));
});

test("remapAnchor preserves identity, tracks shifted lines, and marks modified/deleted lines outdated", () => {
	const initialLines = ["fn main() {", "    let x = 42;", "}"];
	const anchor = {
		filePath: "src/main.rs",
		line: 2,
		side: "new",
		lineHash: hashLineContent(initialLines[1]),
		revisionId: "working",
		status: "current",
		remappedLine: 2,
	};

	const same = remapAnchor(anchor, initialLines);
	assert.equal(same.status, "current");
	assert.equal(same.remappedLine, 2);

	const shifted = remapAnchor(anchor, ["// header", ...initialLines]);
	assert.equal(shifted.status, "current");
	assert.equal(shifted.remappedLine, 3);

	const modified = remapAnchor(anchor, ["// header", "fn main() {", "    let x = 99;", "}"]);
	assert.equal(modified.status, "outdated");
	assert.equal(modified.remappedLine, null);

	const deleted = remapAnchor(anchor, null);
	assert.equal(deleted.status, "outdated");

	const keyA = buildHandoffIdempotencyKey("/repo", "conv-1", ["c2", "c1", "c1"]);
	const keyB = buildHandoffIdempotencyKey("/repo", "conv-1", ["c1", "c2"]);
	assert.equal(keyA, keyB);

	const counts = countAnchorStatuses([
		{ id: "c1", repoId: "r", authorId: "u", body: "ok", anchor: same, createdAtMs: 1, updatedAtMs: 1 },
		{ id: "c2", repoId: "r", authorId: "u", body: "stale", anchor: modified, createdAtMs: 2, updatedAtMs: 2 },
	]);
	assert.deepEqual(counts, { current: 1, outdated: 1 });
	assert.ok(formatReviewSummary([{ id: "c1", repoId: "r", authorId: "u", body: "ok", anchor: same, createdAtMs: 1, updatedAtMs: 1 }]).includes("src/main.rs:2"));
});

test("virtualizer and syntax highlighter render bounded windows for 5000-line diffs", () => {
	const lines = Array.from({ length: 5000 }, (_, i) => `+export const value_${i} = ${i}; // note`);
	const raw = ["diff --git a/big.ts b/big.ts", "@@ -0,0 +1,5000 @@", ...lines].join("\n");
	const [file] = parseUnifiedDiff(raw, "working", 2 * 1024 * 1024, 10_000);
	const rows = flattenFileDiff(file);
	assert.equal(rows.length, 5001);

	const win = computeDiffWindow({ totalRows: rows.length, scrollTop: 0, viewportHeight: 480, rowHeight: 24, overscan: 8 });
	assert.equal(win.startIndex, 0);
	assert.ok(win.visibleCount <= 40, `expected bounded virtualized window, got ${win.visibleCount}`);
	assert.equal(win.totalHeightPx, 5001 * 24);

	assert.equal(detectLanguage("src/app.ts"), "ts");
	assert.equal(detectLanguage("src/lib.rs"), "rust");
	const tokens = highlightLine("export const count = 42; // ok", "ts");
	assert.ok(tokens.some((t) => t.kind === "keyword" && t.text === "const"));
	assert.ok(tokens.some((t) => t.kind === "number" && t.text === "42"));
	assert.ok(tokens.some((t) => t.kind === "comment"));
});
