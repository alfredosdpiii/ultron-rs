import type { HistoryEntry, SessionWsEvent } from "./api.ts";

export type SubState = {
	readonly status: "connecting" | "connected" | "closed";
	readonly entries: readonly HistoryEntry[];
	readonly firstPageMs: number | null;
	readonly epoch: number;
};

export type SubMap = Readonly<Record<string, SubState>>;

const EMPTY_SUB: SubState = { status: "connecting", entries: [], firstPageMs: null, epoch: 1 };

export function formatSubSummary(activeEpoch: number, sub?: SubState): string {
	if (!sub) return `ws:idle epoch:${activeEpoch} entries:0`;
	return `ws:${sub.status} epoch:${sub.epoch} entries:${sub.entries.length}`;
}

export function setSubStatus(prev: SubMap, sessionId: string, status: SubState["status"]): SubMap {
	const cur = prev[sessionId] ?? EMPTY_SUB;
	return { ...prev, [sessionId]: { ...cur, status } };
}

export function reduceWsEvent(prev: SubMap, sessionId: string, ev: SessionWsEvent): SubMap {
	const cur = prev[sessionId] ?? EMPTY_SUB;
	switch (ev.type) {
		case "first-page":
			return {
				...prev,
				[sessionId]: {
					status: "connected",
					entries: ev.page.entries,
					firstPageMs: Math.max(0, ev.firstPageTsMs - ev.openTsMs),
					epoch: ev.session.activeEpoch,
				},
			};
		case "history-appended": {
			const hasSeq = cur.entries.some((e) => e.seq === ev.entry.seq);
			const entries = hasSeq ? cur.entries : [...cur.entries, ev.entry];
			return { ...prev, [sessionId]: { ...cur, entries, epoch: ev.entry.epoch } };
		}
		case "apply-coordinated":
			return { ...prev, [sessionId]: { ...cur, epoch: ev.newEpoch } };
		case "session-removed":
			return { ...prev, [sessionId]: { ...cur, status: "closed", epoch: 0 } };
		default:
			return prev;
	}
}
