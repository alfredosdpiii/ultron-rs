export type EntryLinkTarget = {
	readonly sessionId?: string;
	readonly branchId?: string;
	readonly entryId: string;
};

export function buildEntryLink(target: EntryLinkTarget, basePath = "/transcript"): string {
	const params = new URLSearchParams();
	if (target.sessionId) params.set("session", target.sessionId);
	if (target.branchId) params.set("branch", target.branchId);
	params.set("entry", target.entryId);
	const cleanBase = basePath.split("#")[0]?.split("?")[0] || "/transcript";
	return `${cleanBase}#${params.toString()}`;
}

export function parseEntryLink(rawHashOrUrl: string): EntryLinkTarget | null {
	const hashIdx = rawHashOrUrl.indexOf("#");
	const raw = hashIdx >= 0 ? rawHashOrUrl.slice(hashIdx + 1) : rawHashOrUrl;
	if (!raw) return null;
	const params = new URLSearchParams(raw);
	const entryId = params.get("entry")?.trim();
	if (!entryId) return null;
	const branchId = params.get("branch")?.trim() || undefined;
	const sessionId = params.get("session")?.trim() || undefined;
	return {
		entryId,
		...(branchId ? { branchId } : {}),
		...(sessionId ? { sessionId } : {}),
	};
}

export function resolveEntryIndex(
	entries: readonly { readonly entryId: string; readonly branchId?: string }[],
	target: EntryLinkTarget,
): number {
	return entries.findIndex(
		(e) => e.entryId === target.entryId && (!target.branchId || !e.branchId || e.branchId === target.branchId),
	);
}

export function computeScrollOffsetForEntry(index: number, rowHeight: number, viewportHeight: number): number {
	if (index < 0 || rowHeight <= 0) return 0;
	const targetTop = index * rowHeight;
	return Math.max(0, Math.round(targetTop - Math.max(0, (viewportHeight - rowHeight) / 3)));
}
