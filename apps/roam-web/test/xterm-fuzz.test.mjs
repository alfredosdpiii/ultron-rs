import assert from "node:assert/strict";
import test from "node:test";
import {
	applyTerminalChunk,
	applyTerminalReplay,
	createTerminalBuffer,
	parseAnsiLine,
	sanitizeClientOutput,
} from "../src/xterm/ansi.ts";
import { sanitizeClipboardPaste } from "../src/xterm/client.ts";

function makeRng(seed) {
	let state = BigInt(seed) & 0xffffffffffffffffn;
	return () => {
		state = (state + 0x9e3779b97f4a7c15n) & 0xffffffffffffffffn;
		let z = state;
		z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & 0xffffffffffffffffn;
		z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & 0xffffffffffffffffn;
		return Number((z ^ (z >> 31n)) & 0xffffffffn);
	};
}

const SAMPLES = [
	"hello world\n",
	"\x1b[31merr\x1b[0m\r\n",
	"\x1b]52;c;c2VjcmV0\x07safe\n",
	"\x1b]8;;https://evil.example\x1b\\x\x1b]8;;\x1b\\",
	"\x1bP$qm\x1b\\tail",
	"\x1b[8;50;120tprogress\r100%\n",
	"🦀 漢字 \x08ok\n",
];

function runFuzzSeed(seed) {
	const rand = makeRng(seed * 997);
	let buf = createTerminalBuffer(80);
	let seq = 0;
	for (let step = 0; step < 250; step++) {
		const prevSeq = buf.lastSeq;
		const payload = SAMPLES[rand() % SAMPLES.length];
		if (rand() % 5 === 0) {
			seq += 1;
			buf = applyTerminalReplay(buf, [{ seq, data: payload, tsMs: step }], rand() % 3 === 0, prevSeq);
		} else {
			const nextSeq = rand() % 4 === 0 ? Math.max(0, seq - 1) : ++seq;
			buf = applyTerminalChunk(buf, { seq: nextSeq, data: payload, tsMs: step });
		}
		assert.ok(buf.lastSeq >= prevSeq, "lastSeq must never regress");
		assert.ok(buf.lines.length <= buf.maxLines, "line buffer must remain bounded");
		for (const line of buf.lines) {
			assert.ok(!line.text.includes("c2VjcmV0"), "OSC 52 payload leaked");
			assert.ok(!line.text.includes("evil.example"), "OSC 8 hyperlink leaked");
			assert.ok(!line.text.includes("$qm"), "DCS leaked");
			assert.ok(Array.isArray(parseAnsiLine(line.text)));
		}
		assert.ok(!sanitizeClipboardPaste(payload).includes("\x1b"), "clipboard paste must strip ESC");
	}
	return 250;
}

test("xterm stateful fuzzer preserves monotonic seq, bounded scrollback, and escape safety", () => {
	assert.equal(sanitizeClientOutput("\x1b]52;c;abc\x07"), "");
	let totalOps = 0;
	for (let seed = 1; seed <= 32; seed++) {
		totalOps += runFuzzSeed(seed);
	}
	assert.equal(totalOps, 8000);
});
