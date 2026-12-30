export type ElementId = {
	readonly bunchId: string;
	readonly counter: number;
};

export type TextAnchor = {
	readonly lineage: string;
	readonly start: ElementId;
	readonly end: ElementId;
};

export type AnchorPlace =
	| { readonly kind: "range"; readonly from: number; readonly to: number }
	| { readonly kind: "deleted" }
	| { readonly kind: "unknown" };

export type IndexBias = "none" | "left" | "right";

export type ActorKind = "human" | "agent";

export type DeleteTarget = {
	readonly bunchId: string;
	readonly startCounter: number;
	readonly count: number;
};

export type InsertOp = {
	readonly kind: "insert";
	readonly opId: string;
	readonly author: string;
	readonly actorKind: ActorKind;
	readonly lamport: number;
	readonly after: ElementId | null;
	readonly bunchId: string;
	readonly startCounter: number;
	readonly text: string;
};

export type DeleteOp = {
	readonly kind: "delete";
	readonly opId: string;
	readonly author: string;
	readonly actorKind: ActorKind;
	readonly lamport: number;
	readonly targets: readonly DeleteTarget[];
};

export type ArticulatedOp = InsertOp | DeleteOp;

export type ArticulatedRun = {
	readonly bunchId: string;
	readonly startCounter: number;
	readonly count: number;
	readonly text: string;
	readonly deleted: boolean;
	readonly lamport: number;
	readonly after: ElementId | null;
};

export type ArticulatedDoc = {
	readonly lineage: string;
	readonly runs: readonly ArticulatedRun[];
	readonly lamport: number;
	readonly nextBunchSeq: number;
	readonly knownOpIds: ReadonlySet<string>;
	readonly pendingOps: readonly ArticulatedOp[];
	readonly appliedOps: readonly ArticulatedOp[];
	readonly cachedText: string;
};

export type ApplyOpResult = {
	readonly doc: ArticulatedDoc;
	readonly applied: boolean;
	readonly buffered: boolean;
	readonly changed: boolean;
};

export type AgentTextEdit = {
	readonly old: string;
	readonly new: string;
};

function compareRunPriority(a: ArticulatedRun, b: { lamport: number; bunchId: string; startCounter: number }): number {
	if (a.lamport !== b.lamport) return a.lamport - b.lamport;
	if (a.bunchId !== b.bunchId) return a.bunchId < b.bunchId ? -1 : 1;
	return a.startCounter - b.startCounter;
}

function isHighSurrogate(code: number): boolean {
	return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
	return code >= 0xdc00 && code <= 0xdfff;
}

export function clampSurrogateBoundary(text: string, index: number, direction: "left" | "right"): number {
	const clamped = Math.max(0, Math.min(text.length, index));
	if (clamped === 0 || clamped === text.length) return clamped;
	const prev = text.charCodeAt(clamped - 1);
	const curr = text.charCodeAt(clamped);
	if (isHighSurrogate(prev) && isLowSurrogate(curr)) {
		return direction === "left" ? clamped - 1 : clamped + 1;
	}
	return clamped;
}

export function createArticulatedDoc(initialText = "", author = "system", lineage = "main"): ArticulatedDoc {
	const base: ArticulatedDoc = {
		lineage,
		runs: [],
		lamport: 0,
		nextBunchSeq: 0,
		knownOpIds: new Set<string>(),
		pendingOps: [],
		appliedOps: [],
		cachedText: "",
	};
	if (initialText.length === 0) return base;
	const op: InsertOp = {
		kind: "insert",
		opId: `${author}:init:0`,
		author,
		actorKind: "human",
		lamport: 1,
		after: null,
		bunchId: `${author}.0`,
		startCounter: 0,
		text: initialText,
	};
	return applyArticulatedOp(base, op).doc;
}

export function docText(doc: ArticulatedDoc): string {
	return doc.cachedText;
}

export function docUtf16Length(doc: ArticulatedDoc): number {
	return doc.cachedText.length;
}

function materializeText(runs: readonly ArticulatedRun[]): string {
	let out = "";
	for (let i = 0; i < runs.length; i++) {
		const run = runs[i];
		if (run && !run.deleted) out += run.text;
	}
	return out;
}

function findRunContaining(runs: readonly ArticulatedRun[], id: ElementId): number {
	for (let i = 0; i < runs.length; i++) {
		const run = runs[i];
		if (
			run &&
			run.bunchId === id.bunchId &&
			id.counter >= run.startCounter &&
			id.counter < run.startCounter + run.count
		) {
			return i;
		}
	}
	return -1;
}

function splitRunAt(runs: ArticulatedRun[], runIdx: number, splitOffset: number): void {
	const run = runs[runIdx];
	if (!run || splitOffset <= 0 || splitOffset >= run.count) return;
	const left: ArticulatedRun = {
		bunchId: run.bunchId,
		startCounter: run.startCounter,
		count: splitOffset,
		text: run.text.slice(0, splitOffset),
		deleted: run.deleted,
		lamport: run.lamport,
		after: run.after,
	};
	const right: ArticulatedRun = {
		bunchId: run.bunchId,
		startCounter: run.startCounter + splitOffset,
		count: run.count - splitOffset,
		text: run.text.slice(splitOffset),
		deleted: run.deleted,
		lamport: run.lamport,
		after: { bunchId: run.bunchId, counter: run.startCounter + splitOffset - 1 },
	};
	runs.splice(runIdx, 1, left, right);
}

function coalesceRuns(runs: ArticulatedRun[]): ArticulatedRun[] {
	if (runs.length <= 1) return runs;
	const out: ArticulatedRun[] = [runs[0]!];
	for (let i = 1; i < runs.length; i++) {
		const prev = out[out.length - 1]!;
		const curr = runs[i]!;
		if (
			prev.deleted === curr.deleted &&
			prev.bunchId === curr.bunchId &&
			prev.lamport === curr.lamport &&
			prev.startCounter + prev.count === curr.startCounter
		) {
			out[out.length - 1] = {
				bunchId: prev.bunchId,
				startCounter: prev.startCounter,
				count: prev.count + curr.count,
				text: prev.text + curr.text,
				deleted: prev.deleted,
				lamport: prev.lamport,
				after: prev.after,
			};
		} else {
			out.push(curr);
		}
	}
	return out;
}

function applyInsertSingle(
	runs: ArticulatedRun[],
	op: InsertOp,
): { readonly applied: boolean; readonly changed: boolean } {
	if (op.text.length === 0) return { applied: true, changed: false };
	if (findRunContaining(runs, { bunchId: op.bunchId, counter: op.startCounter }) !== -1) {
		return { applied: true, changed: false };
	}

	let insertPos = 0;
	if (op.after !== null) {
		const parentIdx = findRunContaining(runs, op.after);
		if (parentIdx === -1) {
			return { applied: false, changed: false };
		}
		const parent = runs[parentIdx]!;
		const offsetWithin = op.after.counter - parent.startCounter + 1;
		if (offsetWithin < parent.count) {
			splitRunAt(runs, parentIdx, offsetWithin);
		}
		insertPos = parentIdx + 1;
	}

	const newRun: ArticulatedRun = {
		bunchId: op.bunchId,
		startCounter: op.startCounter,
		count: op.text.length,
		text: op.text,
		deleted: false,
		lamport: op.lamport,
		after: op.after,
	};

	while (insertPos < runs.length && compareRunPriority(runs[insertPos]!, newRun) > 0) {
		insertPos++;
	}

	runs.splice(insertPos, 0, newRun);
	return { applied: true, changed: true };
}

function applyDeleteSingle(
	runs: ArticulatedRun[],
	op: DeleteOp,
): { readonly applied: boolean; readonly changed: boolean } {
	let changed = false;
	for (const target of op.targets) {
		if (target.count <= 0) continue;
		const targetEnd = target.startCounter + target.count;
		let cursor = target.startCounter;
		while (cursor < targetEnd) {
			const idx = findRunContaining(runs, { bunchId: target.bunchId, counter: cursor });
			if (idx === -1) {
				return { applied: false, changed: false };
			}
			const run = runs[idx]!;
			const runEnd = run.startCounter + run.count;
			const sliceStart = cursor - run.startCounter;
			const sliceEnd = Math.min(runEnd, targetEnd) - run.startCounter;
			if (!run.deleted) {
				let targetIdx = idx;
				if (sliceStart > 0) {
					splitRunAt(runs, targetIdx, sliceStart);
					targetIdx += 1;
				}
				const lenToDelete = sliceEnd - sliceStart;
				if (lenToDelete < runs[targetIdx]!.count) {
					splitRunAt(runs, targetIdx, lenToDelete);
				}
				const curRun = runs[targetIdx]!;
				runs[targetIdx] = {
					...curRun,
					deleted: true,
				};
				changed = true;
			}
			cursor = Math.min(runEnd, targetEnd);
		}
	}
	return { applied: true, changed };
}

export function applyArticulatedOp(doc: ArticulatedDoc, op: ArticulatedOp): ApplyOpResult {
	if (doc.knownOpIds.has(op.opId)) {
		return { doc, applied: false, buffered: false, changed: false };
	}

	const runs = doc.runs.slice();
	const result = op.kind === "insert" ? applyInsertSingle(runs, op) : applyDeleteSingle(runs, op);

	if (!result.applied) {
		if (doc.pendingOps.some((p) => p.opId === op.opId)) {
			return { doc, applied: false, buffered: true, changed: false };
		}
		return {
			doc: {
				...doc,
				pendingOps: [...doc.pendingOps, op],
			},
			applied: false,
			buffered: true,
			changed: false,
		};
	}

	const known = new Set(doc.knownOpIds);
	known.add(op.opId);
	const appliedOps = [...doc.appliedOps, op];
	let lamport = Math.max(doc.lamport, op.lamport);
	let changed = result.changed;

	let pending = doc.pendingOps.slice();
	let progressed = true;
	while (progressed && pending.length > 0) {
		progressed = false;
		const nextPending: ArticulatedOp[] = [];
		for (const candidate of pending) {
			if (known.has(candidate.opId)) continue;
			const step = candidate.kind === "insert" ? applyInsertSingle(runs, candidate) : applyDeleteSingle(runs, candidate);
			if (step.applied) {
				known.add(candidate.opId);
				appliedOps.push(candidate);
				lamport = Math.max(lamport, candidate.lamport);
				changed = changed || step.changed;
				progressed = true;
			} else {
				nextPending.push(candidate);
			}
		}
		pending = nextPending;
	}

	const coalesced = coalesceRuns(runs);
	return {
		doc: {
			lineage: doc.lineage,
			runs: coalesced,
			lamport,
			nextBunchSeq: doc.nextBunchSeq,
			knownOpIds: known,
			pendingOps: pending,
			appliedOps,
			cachedText: changed ? materializeText(coalesced) : doc.cachedText,
		},
		applied: true,
		buffered: false,
		changed,
	};
}

export function elementIdAt(doc: ArticulatedDoc, indexUtf16: number): ElementId | null {
	if (indexUtf16 < 0) return null;
	let pos = 0;
	for (const run of doc.runs) {
		if (run.deleted) continue;
		if (indexUtf16 < pos + run.count) {
			return { bunchId: run.bunchId, counter: run.startCounter + (indexUtf16 - pos) };
		}
		pos += run.count;
	}
	return null;
}

export function indexOfId(doc: ArticulatedDoc, id: ElementId, bias: IndexBias): number | null {
	let presentBefore = 0;
	for (const run of doc.runs) {
		if (run.bunchId === id.bunchId && id.counter >= run.startCounter && id.counter < run.startCounter + run.count) {
			if (!run.deleted) {
				return presentBefore + (id.counter - run.startCounter);
			}
			if (bias === "none") return null;
			if (bias === "left") return presentBefore - 1;
			return presentBefore;
		}
		if (!run.deleted) {
			presentBefore += run.count;
		}
	}
	return null;
}

export function anchorOf(doc: ArticulatedDoc, fromUtf16: number, toUtf16: number): TextAnchor | null {
	if (fromUtf16 < 0 || fromUtf16 >= toUtf16 || toUtf16 > doc.cachedText.length) return null;
	const start = elementIdAt(doc, fromUtf16);
	const end = elementIdAt(doc, toUtf16 - 1);
	if (!start || !end) return null;
	return { lineage: doc.lineage, start, end };
}

export function placeOf(doc: ArticulatedDoc, anchor: TextAnchor): AnchorPlace {
	if (anchor.lineage !== doc.lineage) return { kind: "unknown" };
	const fromIdx = indexOfId(doc, anchor.start, "right");
	if (fromIdx === null) return { kind: "unknown" };
	const endIdx = indexOfId(doc, anchor.end, "left");
	if (endIdx === null) return { kind: "unknown" };
	const toIdx = endIdx + 1;
	if (toIdx > fromIdx) {
		return { kind: "range", from: fromIdx, to: toIdx };
	}
	return { kind: "deleted" };
}

export function buildInsertOp(
	doc: ArticulatedDoc,
	indexUtf16: number,
	text: string,
	author: string,
	actorKind: ActorKind,
): { readonly doc: ArticulatedDoc; readonly op: InsertOp | null } {
	if (text.length === 0) return { doc, op: null };
	const clamped = Math.max(0, Math.min(doc.cachedText.length, indexUtf16));
	const after = clamped === 0 ? null : elementIdAt(doc, clamped - 1);
	const seq = doc.nextBunchSeq + 1;
	const lamport = doc.lamport + 1;
	const bunchId = `${author}.${seq.toString(36)}`;
	const op: InsertOp = {
		kind: "insert",
		opId: `${author}:${seq}:${lamport}`,
		author,
		actorKind,
		lamport,
		after,
		bunchId,
		startCounter: 0,
		text,
	};
	const applied = applyArticulatedOp({ ...doc, nextBunchSeq: seq }, op);
	return { doc: applied.doc, op };
}

export function buildDeleteOp(
	doc: ArticulatedDoc,
	fromUtf16: number,
	toUtf16: number,
	author: string,
	actorKind: ActorKind,
): { readonly doc: ArticulatedDoc; readonly op: DeleteOp | null } {
	const start = Math.max(0, Math.min(doc.cachedText.length, fromUtf16));
	const end = Math.max(start, Math.min(doc.cachedText.length, toUtf16));
	if (end <= start) return { doc, op: null };

	const targets: DeleteTarget[] = [];
	let pos = 0;
	for (const run of doc.runs) {
		if (run.deleted) continue;
		const runEnd = pos + run.count;
		const overlapStart = Math.max(pos, start);
		const overlapEnd = Math.min(runEnd, end);
		if (overlapEnd > overlapStart) {
			targets.push({
				bunchId: run.bunchId,
				startCounter: run.startCounter + (overlapStart - pos),
				count: overlapEnd - overlapStart,
			});
		}
		pos = runEnd;
		if (pos >= end) break;
	}

	if (targets.length === 0) return { doc, op: null };
	const seq = doc.nextBunchSeq + 1;
	const lamport = doc.lamport + 1;
	const op: DeleteOp = {
		kind: "delete",
		opId: `${author}:del:${seq}:${lamport}`,
		author,
		actorKind,
		lamport,
		targets,
	};
	const applied = applyArticulatedOp({ ...doc, nextBunchSeq: seq }, op);
	return { doc: applied.doc, op };
}

export function diffTextToArticulatedOps(
	doc: ArticulatedDoc,
	nextText: string,
	author: string,
	actorKind: ActorKind,
): { readonly doc: ArticulatedDoc; readonly ops: readonly ArticulatedOp[] } {
	const current = doc.cachedText;
	if (current === nextText) return { doc, ops: [] };

	let prefix = 0;
	const minLen = Math.min(current.length, nextText.length);
	while (prefix < minLen && current.charCodeAt(prefix) === nextText.charCodeAt(prefix)) {
		prefix++;
	}
	prefix = clampSurrogateBoundary(current, prefix, "left");

	let suffix = 0;
	while (
		suffix < current.length - prefix &&
		suffix < nextText.length - prefix &&
		current.charCodeAt(current.length - 1 - suffix) === nextText.charCodeAt(nextText.length - 1 - suffix)
	) {
		suffix++;
	}
	if (suffix > 0) {
		const curBoundary = current.length - suffix;
		const adjusted = clampSurrogateBoundary(current, curBoundary, "right");
		suffix = current.length - adjusted;
	}

	const delFrom = prefix;
	const delTo = current.length - suffix;
	const insText = nextText.slice(prefix, nextText.length - suffix);

	let working = doc;
	const ops: ArticulatedOp[] = [];
	if (delTo > delFrom) {
		const deleted = buildDeleteOp(working, delFrom, delTo, author, actorKind);
		working = deleted.doc;
		if (deleted.op) ops.push(deleted.op);
	}
	if (insText.length > 0) {
		const inserted = buildInsertOp(working, delFrom, insText, author, actorKind);
		working = inserted.doc;
		if (inserted.op) ops.push(inserted.op);
	}
	return { doc: working, ops };
}

export function applyAgentEdits(
	doc: ArticulatedDoc,
	edits: readonly AgentTextEdit[],
	agentId: string,
): { readonly ok: true; readonly doc: ArticulatedDoc; readonly ops: readonly ArticulatedOp[] } | { readonly ok: false; readonly error: string } {
	let working = doc;
	const allOps: ArticulatedOp[] = [];
	for (const edit of edits) {
		if (edit.old.length === 0) {
			return { ok: false, error: "agent edit old text must be non-empty" };
		}
		const text = working.cachedText;
		const first = text.indexOf(edit.old);
		if (first === -1) {
			return { ok: false, error: `agent edit target not found: ${edit.old.slice(0, 40)}` };
		}
		if (text.indexOf(edit.old, first + 1) !== -1) {
			return { ok: false, error: `agent edit target is ambiguous: ${edit.old.slice(0, 40)}` };
		}
		const del = buildDeleteOp(working, first, first + edit.old.length, agentId, "agent");
		working = del.doc;
		if (del.op) allOps.push(del.op);
		if (edit.new.length > 0) {
			const ins = buildInsertOp(working, first, edit.new, agentId, "agent");
			working = ins.doc;
			if (ins.op) allOps.push(ins.op);
		}
	}
	return { ok: true, doc: working, ops: allOps };
}
