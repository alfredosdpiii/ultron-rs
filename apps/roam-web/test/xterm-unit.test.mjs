import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
	applyTerminalChunk,
	applyTerminalReplay,
	createTerminalBuffer,
	parseAnsiLine,
	sanitizeClientOutput,
} from "../src/xterm/ansi.ts";
import { buildTerminalWsUrl, encodeMobileKey, sanitizeClipboardPaste } from "../src/xterm/client.ts";

describe("xterm ansi & buffer model", () => {
	it("strips hostile OSC 52, OSC 8, DCS, and CSI window ops while preserving SGR colors", () => {
		const hostile =
			"\x1b[32mgreen\x1b[0m" +
			"\x1b]52;c;c2VjcmV0\x07" +
			"\x1b]8;;https://evil.example\x1b\\link\x1b]8;;\x1b\\" +
			"\x1bP$qm\x1b\\" +
			"\x1b[8;50;120t" +
			"ok";
		const clean = sanitizeClientOutput(hostile);
		assert.ok(clean.includes("\x1b[32mgreen\x1b[0m"));
		assert.ok(clean.includes("ok"));
		assert.ok(!clean.includes("52;"));
		assert.ok(!clean.includes("evil.example"));
		assert.ok(!clean.includes("$qm"));
		assert.ok(!clean.includes("120t"));
	});

	it("parses SGR foreground/bold/reset spans", () => {
		const spans = parseAnsiLine("\x1b[1;32mhello\x1b[0m world");
		assert.equal(spans.length, 2);
		assert.equal(spans[0].text, "hello");
		assert.equal(spans[0].style.bold, true);
		assert.equal(spans[0].style.fg, "#a6e3a1");
		assert.equal(spans[1].text, " world");
		assert.equal(spans[1].style.fg, undefined);
	});

	it("enforces strictly monotonic sequence deduplication and tracks replay gaps", () => {
		let buf = createTerminalBuffer(50);
		buf = applyTerminalChunk(buf, { seq: 1, data: "line1\n", tsMs: 10 });
		buf = applyTerminalChunk(buf, { seq: 1, data: "duplicate\n", tsMs: 11 });
		buf = applyTerminalChunk(buf, { seq: 2, data: "line2\rreplace2\n", tsMs: 12 });
		assert.equal(buf.lastSeq, 2);
		assert.equal(buf.lines[0].text, "line1");
		assert.equal(buf.lines[1].text, "replace2");

		buf = applyTerminalReplay(
			buf,
			[
				{ seq: 2, data: "stale", tsMs: 12 },
				{ seq: 5, data: "after-gap\n", tsMs: 15 },
			],
			true,
			4,
		);
		assert.equal(buf.lastSeq, 5);
		assert.equal(buf.gapCount, 1);
		assert.equal(buf.truncatedBeforeSeq, 4);
		assert.ok(buf.lines.some((l) => l.text === "after-gap"));
	});

	it("encodes mobile keys, sanitizes clipboard paste, and builds WS attach URL", () => {
		assert.equal(encodeMobileKey("ctrl-c"), "\x03");
		assert.equal(encodeMobileKey("esc"), "\x1b");
		assert.equal(encodeMobileKey("up"), "\x1b[A");
		assert.equal(sanitizeClipboardPaste("echo \x1b]52;c;bad\x07hi\n"), "echo ]52;c;badhi\n");

		const wsUrl = buildTerminalWsUrl("http://127.0.0.1:4100", "term-1", "tkt-9", 42, 80, 24);
		assert.ok(wsUrl.startsWith("ws://127.0.0.1:4100/_ultron-roam/terminals/ws?"));
		assert.ok(wsUrl.includes("id=term-1"));
		assert.ok(wsUrl.includes("ticket=tkt-9"));
		assert.ok(wsUrl.includes("afterSeq=42"));
	});
});
