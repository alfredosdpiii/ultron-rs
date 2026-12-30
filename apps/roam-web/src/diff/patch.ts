import type { FileChangeStatus, FileDiff, FlattenedDiffRow, VcsDiffHunk, VcsDiffLine } from "./types.ts";

const FNV_OFFSET = 0xcbf29ce484222325n;
const FNV_PRIME = 0x0100000001b3n;
const U64_MASK = 0xffffffffffffffffn;
const UTF8_ENCODER = new TextEncoder();

export function hashLineContent(line: string): string {
	const bytes = UTF8_ENCODER.encode(line);
	let hash = FNV_OFFSET;
	for (let i = 0; i < bytes.length; i++) {
		hash ^= BigInt(bytes[i] ?? 0);
		hash = (hash * FNV_PRIME) & U64_MASK;
	}
	return hash.toString(16).padStart(16, "0");
}

interface RangePair {
	readonly start: number;
	readonly count: number;
}

interface HunkHeaderSpec {
	readonly oldStart: number;
	readonly oldCount: number;
	readonly newStart: number;
	readonly newCount: number;
}

function parseRange(spec: string): RangePair | null {
	const comma = spec.indexOf(",");
	if (comma === -1) {
		const start = Number.parseInt(spec, 10);
		return Number.isFinite(start) ? { start, count: 1 } : null;
	}
	const start = Number.parseInt(spec.slice(0, comma), 10);
	const count = Number.parseInt(spec.slice(comma + 1), 10);
	return Number.isFinite(start) && Number.isFinite(count) ? { start, count } : null;
}

export function parseHunkHeader(line: string): HunkHeaderSpec | null {
	if (!line.startsWith("@@ -")) return null;
	const end = line.indexOf(" @@", 4);
	if (end === -1) return null;
	const body = line.slice(4, end);
	const plusIdx = body.indexOf(" +");
	if (plusIdx === -1) return null;
	const oldR = parseRange(body.slice(0, plusIdx));
	const newR = parseRange(body.slice(plusIdx + 2));
	if (!oldR || !newR) return null;
	return { oldStart: oldR.start, oldCount: oldR.count, newStart: newR.start, newCount: newR.count };
}

function stripDiffPrefix(raw: string): string {
	const trimmed = raw.trim().replace(/^"|"$/g, "");
	return /^[abiwco]\//.test(trimmed) ? trimmed.slice(2) : trimmed;
}

function parseHeaderPaths(line: string): { readonly left: string; readonly right: string } {
	const rest = line.slice("diff --git ".length);
	const splitAt = rest.indexOf(" b/");
	if (splitAt !== -1) {
		return { left: stripDiffPrefix(rest.slice(0, splitAt)), right: stripDiffPrefix(rest.slice(splitAt + 1)) };
	}
	const parts = rest.trim().split(/\s+/);
	return { left: stripDiffPrefix(parts[0] ?? "unknown"), right: stripDiffPrefix(parts[1] ?? "unknown") };
}

function isWhitespaceOnlyHunks(hunks: readonly VcsDiffHunk[]): boolean {
	let removed = "";
	let added = "";
	let saw = false;
	for (const hunk of hunks) {
		for (const line of hunk.lines) {
			if (line.kind === "removed") {
				saw = true;
				removed += line.content.replace(/\s+/g, "");
			} else if (line.kind === "added") {
				saw = true;
				added += line.content.replace(/\s+/g, "");
			}
		}
	}
	return saw && removed === added;
}

class FileDiffAccumulator {
	path: string;
	oldPath: string | null;
	status: FileChangeStatus = "modified";
	isBinary = false;
	truncated = false;
	truncationReason: string | null = null;
	totalBytes = 0;
	totalLines = 0;
	hunks: VcsDiffHunk[] = [];
	currentHunk: { header: string; oldStart: number; oldCount: number; newStart: number; newCount: number; lines: VcsDiffLine[] } | null = null;
	oldCursor = 0;
	newCursor = 0;
	readonly revisionId: string;

	constructor(left: string, right: string, revisionId: string) {
		this.path = right;
		this.oldPath = left !== right ? left : null;
		this.revisionId = revisionId;
	}

	applyMeta(line: string): boolean {
		if (line.startsWith("rename from ")) {
			this.status = "renamed";
			this.oldPath = line.slice("rename from ".length).trim();
		} else if (line.startsWith("rename to ")) {
			this.status = "renamed";
			this.path = line.slice("rename to ".length).trim();
		} else if (line.startsWith("copy from ")) {
			this.status = "copied";
			this.oldPath = line.slice("copy from ".length).trim();
		} else if (line.startsWith("copy to ")) {
			this.status = "copied";
			this.path = line.slice("copy to ".length).trim();
		} else if (line.startsWith("new file mode ")) {
			this.status = "added";
		} else if (line.startsWith("deleted file mode ")) {
			this.status = "deleted";
		} else if ((line.startsWith("Binary files ") && line.endsWith(" differ")) || line === "GIT binary patch") {
			this.isBinary = true;
		} else {
			return line.startsWith("--- ") || line.startsWith("+++ ") || line.startsWith("index ");
		}
		return true;
	}

	startHunk(line: string): void {
		if (this.currentHunk) this.hunks.push(this.currentHunk);
		const spec = parseHunkHeader(line);
		if (!spec) {
			this.currentHunk = null;
			return;
		}
		this.oldCursor = spec.oldStart;
		this.newCursor = spec.newStart;
		this.currentHunk = { header: line, ...spec, lines: [] };
	}

	decodeLine(line: string): VcsDiffLine | null {
		if (line.startsWith("+")) {
			const content = line.slice(1);
			return { oldLine: null, newLine: this.newCursor++, kind: "added", content, lineHash: hashLineContent(content) };
		}
		if (line.startsWith("-")) {
			const content = line.slice(1);
			return { oldLine: this.oldCursor++, newLine: null, kind: "removed", content, lineHash: hashLineContent(content) };
		}
		if (line.startsWith(" ")) {
			const content = line.slice(1);
			return { oldLine: this.oldCursor++, newLine: this.newCursor++, kind: "context", content, lineHash: hashLineContent(content) };
		}
		return null;
	}

	pushLine(line: string, maxBytes: number, maxLines: number): void {
		this.totalBytes += line.length + 1;
		if (this.applyMeta(line) || this.isBinary) return;
		if (line.startsWith("@@ ")) {
			this.startHunk(line);
			return;
		}
		if (!this.currentHunk) return;
		this.totalLines += 1;
		if (this.totalBytes > maxBytes || this.totalLines > maxLines) {
			if (!this.truncated) {
				this.truncated = true;
				this.truncationReason = `patch exceeded limit (maxBytes=${maxBytes}, maxLines=${maxLines})`;
			}
			return;
		}
		const decoded = this.decodeLine(line);
		if (decoded) this.currentHunk.lines.push(decoded);
	}

	finish(): FileDiff {
		if (this.currentHunk) {
			this.hunks.push(this.currentHunk);
			this.currentHunk = null;
		}
		return {
			path: this.path,
			oldPath: this.oldPath,
			status: this.status,
			isBinary: this.isBinary,
			isWhitespaceOnly: !this.isBinary && !this.truncated && isWhitespaceOnlyHunks(this.hunks),
			truncated: this.truncated,
			truncationReason: this.truncationReason,
			totalBytes: this.totalBytes,
			totalLines: this.totalLines,
			hunks: this.hunks,
			revisionId: this.revisionId,
		};
	}
}

export function parseUnifiedDiff(
	raw: string,
	revisionId: string,
	maxBytes = 1024 * 1024,
	maxLines = 12_000,
): FileDiff[] {
	const files: FileDiff[] = [];
	let current: FileDiffAccumulator | null = null;
	for (const line of raw.split(/\r?\n/)) {
		if (line.startsWith("diff --git ")) {
			if (current) files.push(current.finish());
			const { left, right } = parseHeaderPaths(line);
			current = new FileDiffAccumulator(left, right, revisionId);
			continue;
		}
		current?.pushLine(line, maxBytes, maxLines);
	}
	if (current) files.push(current.finish());
	return files;
}

export function flattenFileDiff(file: FileDiff): FlattenedDiffRow[] {
	const rows: FlattenedDiffRow[] = [];
	for (let h = 0; h < file.hunks.length; h++) {
		const hunk = file.hunks[h];
		if (!hunk) continue;
		rows.push({ rowType: "hunk", key: `${file.path}:h${h}`, hunkIndex: h, header: hunk.header });
		for (let i = 0; i < hunk.lines.length; i++) {
			const line = hunk.lines[i];
			if (!line) continue;
			rows.push({ rowType: "line", key: `${file.path}:h${h}:l${i}`, hunkIndex: h, line });
		}
	}
	return rows;
}
