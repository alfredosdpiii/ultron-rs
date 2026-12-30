import type { ElevationStatus, ObjectSummary } from "../frame/model.ts";

export type FocusableLike = {
	readonly focus: () => void;
};

export type FocusRestorer = {
	readonly capture: (el: FocusableLike | null) => void;
	readonly restore: () => boolean;
	readonly peek: () => FocusableLike | null;
};

export function createFocusRestorer(): FocusRestorer {
	const stack: FocusableLike[] = [];
	return {
		capture(el) {
			if (el) stack.push(el);
		},
		restore() {
			const target = stack.pop();
			if (!target) return false;
			target.focus();
			return true;
		},
		peek() {
			return stack.length > 0 ? (stack[stack.length - 1] ?? null) : null;
		},
	};
}

export function validateSiblingName(
	objects: readonly ObjectSummary[],
	parentId: string | null,
	candidateName: string,
	excludeId?: string,
): { readonly ok: boolean; readonly error?: string } {
	const trimmed = candidateName.trim();
	if (trimmed.length === 0) {
		return { ok: false, error: "Name cannot be empty." };
	}
	const lower = trimmed.toLowerCase();
	const duplicate = objects.some(
		(o) => !o.archived && o.parentId === parentId && o.id !== excludeId && o.name.toLowerCase() === lower,
	);
	if (duplicate) {
		return { ok: false, error: `An object named "${trimmed}" already exists in this location.` };
	}
	return { ok: true };
}

export function isElevationValid(elevation: ElevationStatus, nowMs: number): boolean {
	if (!elevation.active || elevation.expiresAtMs === null) return false;
	return nowMs < elevation.expiresAtMs;
}

export function checkProtectedControl(
	elevation: ElevationStatus,
	nowMs: number,
): { readonly allowed: boolean; readonly reason?: string } {
	if (isElevationValid(elevation, nowMs)) return { allowed: true };
	return { allowed: false, reason: "Elevation expired or inactive. Re-elevate before running this protected action." };
}

export function wouldCreateMoveCycle(
	objects: readonly ObjectSummary[],
	objectId: string,
	newParentId: string | null,
): boolean {
	if (newParentId === null) return false;
	const byId = new Map<string, ObjectSummary>();
	for (const obj of objects) byId.set(obj.id, obj);
	let cursor: string | null = newParentId;
	let guard = 0;
	while (cursor !== null) {
		if (cursor === objectId) return true;
		guard += 1;
		if (guard > objects.length + 1) return true;
		cursor = byId.get(cursor)?.parentId ?? null;
	}
	return false;
}

export function reorderIds(ids: readonly string[], fromIndex: number, toIndex: number): string[] {
	if (fromIndex < 0 || fromIndex >= ids.length || toIndex < 0 || toIndex >= ids.length) {
		return [...ids];
	}
	const next = [...ids];
	const [moved] = next.splice(fromIndex, 1);
	if (moved !== undefined) next.splice(toIndex, 0, moved);
	return next;
}

export function canConfirmArchive(
	typedConfirm: string,
	expectedName: string,
	checkboxChecked: boolean,
	elevation: ElevationStatus,
	nowMs: number,
): { readonly ok: boolean; readonly reason?: string } {
	if (!checkboxChecked || typedConfirm.trim().toLowerCase() !== expectedName.trim().toLowerCase()) {
		return { ok: false, reason: "Confirm the object name and check the destructive confirmation box." };
	}
	const elev = checkProtectedControl(elevation, nowMs);
	if (!elev.allowed) return { ok: false, reason: elev.reason };
	return { ok: true };
}

export type WindowSlice<T> = {
	readonly items: readonly T[];
	readonly startIndex: number;
	readonly endIndex: number;
	readonly totalCount: number;
};

export function computeSettingsWindow<T>(
	allItems: readonly T[],
	scrollIndex: number,
	windowSize = 50,
): WindowSlice<T> {
	const totalCount = allItems.length;
	const clampedSize = Math.max(1, windowSize);
	const maxStart = Math.max(0, totalCount - clampedSize);
	const startIndex = Math.max(0, Math.min(scrollIndex, maxStart));
	const endIndex = Math.min(totalCount, startIndex + clampedSize);
	return {
		items: allItems.slice(startIndex, endIndex),
		startIndex,
		endIndex,
		totalCount,
	};
}
