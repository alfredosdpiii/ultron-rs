export type ScrollbackChunk = {
	readonly seq: number;
	readonly data: string;
	readonly tsMs: number;
};

export type AnsiStyle = {
	readonly fg?: string;
	readonly bg?: string;
	readonly bold?: boolean;
	readonly dim?: boolean;
	readonly underline?: boolean;
};

export type AnsiSpan = {
	readonly id: string;
	readonly text: string;
	readonly style: AnsiStyle;
};

export type TerminalLine = {
	readonly id: number;
	readonly text: string;
};

export type TerminalBufferState = {
	readonly lines: readonly TerminalLine[];
	readonly nextLineId: number;
	readonly lastSeq: number;
	readonly gapCount: number;
	readonly truncatedBeforeSeq: number;
	readonly maxLines: number;
};

const SGR_FG_COLORS: Readonly<Record<number, string>> = {
	30: "#1e1e2e",
	31: "#f38ba8",
	32: "#a6e3a1",
	33: "#f9e2af",
	34: "#89b4fa",
	35: "#cba6f7",
	36: "#94e2d5",
	37: "#cdd6f4",
	90: "#6c7086",
	91: "#f38ba8",
	92: "#a6e3a1",
	93: "#f9e2af",
	94: "#89b4fa",
	95: "#cba6f7",
	96: "#94e2d5",
	97: "#ffffff",
};

const SGR_BG_COLORS: Readonly<Record<number, string>> = {
	40: "#1e1e2e",
	41: "#452734",
	42: "#263c2d",
	43: "#453a24",
	44: "#25334a",
	45: "#3b2c4c",
	46: "#233c3a",
	47: "#585b70",
};

const HOSTILE_OSC_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\|$)/g;
const HOSTILE_STR_RE = /\x1b[PX^_][^\x1b]*(?:\x1b\\|$)/g;
const CSI_ANY_RE = /\x1b\[([\x20-\x3f]*)([^\x20-\x3f])?/g;
const SAFE_CSI_FINALS = "mABCDEFGHfJKST";
const SGR_SPLIT_RE = /(\x1b\[[0-9;]*m)/g;

/**
 * Defense-in-depth client-side escape sanitizer: strips OSC 52 clipboard exfiltration,
 * OSC title/hyperlink sequences, DCS/DECRQSS strings, and CSI window/device queries.
 */
export function sanitizeClientOutput(raw: string): string {
	const withoutStrings = raw.replace(HOSTILE_OSC_RE, "").replace(HOSTILE_STR_RE, "");
	const filteredCsi = withoutStrings.replace(CSI_ANY_RE, (match, _params, finalCh) =>
		finalCh && SAFE_CSI_FINALS.includes(finalCh) ? match : "",
	);
	let out = "";
	for (let i = 0; i < filteredCsi.length; i++) {
		const code = filteredCsi.charCodeAt(i);
		const safe =
			code === 0x1b || (code >= 0x20 && code !== 0x7f) || code === 0x0a || code === 0x0d || code === 0x09 || code === 0x08;
		if (safe) out += filteredCsi[i];
	}
	return out;
}

export function parseAnsiLine(line: string): readonly AnsiSpan[] {
	const spans: AnsiSpan[] = [];
	let style: AnsiStyle = {};
	let offset = 0;
	for (const part of line.split(SGR_SPLIT_RE)) {
		if (!part) continue;
		if (part.startsWith("\x1b[") && part.endsWith("m")) {
			style = applySgrCodes(style, part.slice(2, -1));
		} else {
			spans.push({ id: `s-${offset}`, text: part, style });
		}
		offset += part.length;
	}
	return spans;
}

function applySgrCodes(current: AnsiStyle, params: string): AnsiStyle {
	const codes = params.length === 0 ? [0] : params.split(";").map((part) => Number.parseInt(part || "0", 10));
	let next: AnsiStyle = { ...current };
	for (const code of codes) {
		if (Number.isNaN(code) || code === 0) next = {};
		else if (code === 1) next = { ...next, bold: true };
		else if (code === 2) next = { ...next, dim: true };
		else if (code === 4) next = { ...next, underline: true };
		else if (code === 22) next = { ...next, bold: false, dim: false };
		else if (code === 24) next = { ...next, underline: false };
		else if (code === 39) next = { ...next, fg: undefined };
		else if (code === 49) next = { ...next, bg: undefined };
		else if (SGR_FG_COLORS[code]) next = { ...next, fg: SGR_FG_COLORS[code] };
		else if (SGR_BG_COLORS[code]) next = { ...next, bg: SGR_BG_COLORS[code] };
	}
	return next;
}

export function createTerminalBuffer(maxLines = 2000): TerminalBufferState {
	return {
		lines: [{ id: 1, text: "" }],
		nextLineId: 2,
		lastSeq: 0,
		gapCount: 0,
		truncatedBeforeSeq: 0,
		maxLines: Math.max(50, maxLines),
	};
}

export function applyLineChars(currentText: string, segment: string): string {
	let text = currentText;
	for (const ch of segment) {
		if (ch === "\r") text = "";
		else if (ch === "\x08") text = text.slice(0, Math.max(0, text.length - 1));
		else text += ch;
	}
	return text;
}

export function applyTerminalChunk(state: TerminalBufferState, chunk: ScrollbackChunk): TerminalBufferState {
	if (chunk.seq <= state.lastSeq) return state;
	const normalized = sanitizeClientOutput(chunk.data).replace(/\r\n/g, "\n");
	const segments = normalized.split("\n");
	const lines = state.lines.length > 0 ? state.lines.map((l) => ({ ...l })) : [{ id: state.nextLineId, text: "" }];
	let nextLineId = state.lines.length > 0 ? state.nextLineId : state.nextLineId + 1;

	const firstSeg = segments[0] ?? "";
	const tail = lines[lines.length - 1];
	if (tail) tail.text = applyLineChars(tail.text, firstSeg);

	for (let i = 1; i < segments.length; i++) {
		lines.push({ id: nextLineId++, text: applyLineChars("", segments[i] ?? "") });
	}
	const trimmed = lines.length > state.maxLines ? lines.slice(lines.length - state.maxLines) : lines;
	return { ...state, lines: trimmed, nextLineId, lastSeq: chunk.seq };
}

export function applyTerminalReplay(
	state: TerminalBufferState,
	chunks: readonly ScrollbackChunk[],
	gap: boolean,
	truncatedBeforeSeq: number,
): TerminalBufferState {
	let next: TerminalBufferState = {
		...state,
		gapCount: gap ? state.gapCount + 1 : state.gapCount,
		truncatedBeforeSeq: Math.max(state.truncatedBeforeSeq, truncatedBeforeSeq),
	};
	for (const chunk of chunks) {
		next = applyTerminalChunk(next, chunk);
	}
	return next;
}
