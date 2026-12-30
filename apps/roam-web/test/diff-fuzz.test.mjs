import assert from "node:assert/strict";
import test from "node:test";
import { remapAnchor } from "../src/diff/anchors.ts";
import { hashLineContent } from "../src/diff/patch.ts";
import { computeDiffWindow } from "../src/diff/virtualizer.ts";

function makeRng(seed) {
	let state = BigInt(seed) ^ 0x9e3779b97f4a7c15n;
	return () => {
		state = (state * 6364136223846793005n + 1442695040888963407n) & 0xffffffffffffffffn;
		return Number(state >> 33n);
	};
}

function runFuzzSeed(seed) {
	const next = makeRng(seed);
	const lines = Array.from({ length: 16 }, (_, i) => `seed_${seed}_line_${i}_v0`);
	const anchors = [];
	let version = 1;
	let ops = 0;

	for (let step = 0; step < 180; step++) {
		ops += 1;
		const action = next() % 4;
		if (action === 0 && lines.length > 0) {
			const idx = next() % lines.length;
			anchors.push({
				filePath: "file.ts",
				line: idx + 1,
				side: "new",
				lineHash: hashLineContent(lines[idx]),
				revisionId: `rev-${version}`,
				status: "current",
				remappedLine: idx + 1,
			});
		} else if (action === 1 && lines.length > 0) {
			version += 1;
			const idx = next() % lines.length;
			lines[idx] = `seed_${seed}_mut_${version}_${idx}`;
		} else if (action === 2) {
			version += 1;
			const idx = next() % (lines.length + 1);
			lines.splice(idx, 0, `seed_${seed}_ins_${version}_${idx}`);
		} else {
			const totalRows = 1 + (next() % 6000);
			const scrollTop = next() % (totalRows * 24);
			const win = computeDiffWindow({ totalRows, scrollTop, viewportHeight: 480, rowHeight: 24, overscan: 8 });
			assert.ok(win.startIndex >= 0 && win.endIndex <= totalRows && win.startIndex <= win.endIndex);
			assert.ok(win.visibleCount <= 40);
		}

		for (const anchor of anchors) {
			const remapped = remapAnchor(anchor, lines);
			const exact = lines[anchor.line - 1] !== undefined && hashLineContent(lines[anchor.line - 1]) === anchor.lineHash;
			const count = lines.filter((l) => hashLineContent(l) === anchor.lineHash).length;
			assert.equal(remapped.status, exact || count === 1 ? "current" : "outdated");
		}
	}
	return ops;
}

test("diff anchor remapping and virtualizer invariants hold across 64 seeds (10k+ ops)", () => {
	let totalOps = 0;
	for (let seed = 0; seed < 64; seed++) {
		totalOps += runFuzzSeed(seed);
	}
	assert.equal(totalOps, 64 * 180);
	assert.ok(totalOps >= 10_000);
});
