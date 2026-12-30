export type PaneAxis = "horizontal" | "vertical";
export type PaneChipKind = "chat" | "files" | "session" | "settings" | "preview" | "terminal";
export type DropZone = "center" | "left" | "right" | "top" | "bottom";
export type FocusDirection = "left" | "right" | "up" | "down";

export const MIN_RATIO_BP = 1500;
export const MAX_RATIO_BP = 8500;
export const DEFAULT_RATIO_BP = 5000;
export const MIN_PANE_PX = 200;
export const PHONE_BREAKPOINT_PX = 480;

export type PaneChip = {
	readonly id: string;
	readonly kind: PaneChipKind;
	readonly title: string;
	readonly resourceId: string;
	readonly closable: boolean;
	readonly pending?: boolean;
	readonly badge?: string;
};

export type PaneLeaf = {
	readonly type: "leaf";
	readonly id: string;
	readonly chips: readonly PaneChip[];
	readonly activeChipId: string | null;
};

export type PaneSplit = {
	readonly type: "split";
	readonly id: string;
	readonly axis: PaneAxis;
	readonly ratioBp: number;
	readonly first: PaneNode;
	readonly second: PaneNode;
};

export type PaneNode = PaneLeaf | PaneSplit;

export type LayoutState = {
	readonly root: PaneNode;
	readonly focusedPaneId: string;
	readonly zoomedPaneId: string | null;
	readonly phoneStack: readonly string[];
	readonly nextId: number;
};

export type PaneRect = {
	readonly x: number;
	readonly y: number;
	readonly width: number;
	readonly height: number;
};

export type TreeValidationResult = {
	readonly ok: boolean;
	readonly violations: readonly string[];
};

export type MoveChipResult = {
	readonly state: LayoutState;
	readonly ok: boolean;
	readonly reason?: string;
};

export type PhoneBackResult = {
	readonly state: LayoutState;
	readonly restoredPaneId: string | null;
};

export function clampRatioBp(ratioBp: number, containerPx?: number, minPanePx = MIN_PANE_PX): number {
	if (!Number.isFinite(ratioBp)) return DEFAULT_RATIO_BP;
	let lo = MIN_RATIO_BP;
	let hi = MAX_RATIO_BP;
	if (typeof containerPx === "number" && Number.isFinite(containerPx) && containerPx > 0) {
		const pxBound = Math.ceil((minPanePx / containerPx) * 10000);
		if (pxBound >= 5000) {
			lo = 5000;
			hi = 5000;
		} else {
			lo = Math.max(lo, pxBound);
			hi = Math.min(hi, 10000 - pxBound);
		}
	}
	return Math.max(lo, Math.min(hi, Math.round(ratioBp)));
}

export function defaultChatChip(resourceId = "session-1"): PaneChip {
	return {
		id: "chip-chat",
		kind: "chat",
		title: "Chat",
		resourceId,
		closable: false,
	};
}

export function defaultFilesChip(resourceId = "workspace-files"): PaneChip {
	return {
		id: "chip-files",
		kind: "files",
		title: "Files",
		resourceId,
		closable: true,
	};
}

export function createInitialLayout(initialChips?: readonly PaneChip[]): LayoutState {
	const chips = initialChips && initialChips.length > 0 ? [...initialChips] : [defaultChatChip()];
	const root: PaneLeaf = {
		type: "leaf",
		id: "pane-1",
		chips,
		activeChipId: chips[0]?.id ?? null,
	};
	return {
		root,
		focusedPaneId: root.id,
		zoomedPaneId: null,
		phoneStack: [root.id],
		nextId: 2,
	};
}

export function collectLeaves(node: PaneNode): readonly PaneLeaf[] {
	if (node.type === "leaf") return [node];
	return [...collectLeaves(node.first), ...collectLeaves(node.second)];
}

export function findLeaf(node: PaneNode, paneId: string): PaneLeaf | null {
	if (node.type === "leaf") return node.id === paneId ? node : null;
	return findLeaf(node.first, paneId) ?? findLeaf(node.second, paneId);
}

export function findSplit(node: PaneNode, splitId: string): PaneSplit | null {
	if (node.type === "leaf") return null;
	if (node.id === splitId) return node;
	return findSplit(node.first, splitId) ?? findSplit(node.second, splitId);
}

export function findNode(node: PaneNode, nodeId: string): PaneNode | null {
	if (node.id === nodeId) return node;
	if (node.type === "leaf") return null;
	return findNode(node.first, nodeId) ?? findNode(node.second, nodeId);
}

export function containsNode(subtree: PaneNode, targetId: string): boolean {
	return findNode(subtree, targetId) !== null;
}

export function canDropNode(root: PaneNode, sourceNodeId: string, targetNodeId: string): { readonly ok: boolean; readonly reason?: string } {
	if (sourceNodeId === targetNodeId) {
		return { ok: false, reason: "Cannot drop a pane onto itself." };
	}
	const source = findNode(root, sourceNodeId);
	if (!source) {
		return { ok: false, reason: "Source pane does not exist." };
	}
	if (!findNode(root, targetNodeId)) {
		return { ok: false, reason: "Target pane does not exist." };
	}
	if (containsNode(source, targetNodeId)) {
		return { ok: false, reason: "Cannot drop an ancestor node into its own descendant." };
	}
	return { ok: true };
}

function walkValidate(
	node: PaneNode,
	seenNodes: Set<string>,
	seenChips: Set<string>,
	violations: string[],
): void {
	if (seenNodes.has(node.id)) {
		violations.push(`cycle-or-duplicate-node:${node.id}`);
		return;
	}
	seenNodes.add(node.id);
	if (node.type === "leaf") {
		for (const chip of node.chips) {
			if (seenChips.has(chip.id)) {
				violations.push(`duplicate-chip:${chip.id}`);
			}
			seenChips.add(chip.id);
		}
		if (node.chips.length === 0) {
			if (node.activeChipId !== null) {
				violations.push(`orphan-active-chip:${node.id}`);
			}
		} else if (!node.activeChipId || !node.chips.some((c) => c.id === node.activeChipId)) {
			violations.push(`invalid-active-chip:${node.id}`);
		}
		return;
	}
	if (node.ratioBp < MIN_RATIO_BP || node.ratioBp > MAX_RATIO_BP) {
		violations.push(`ratio-out-of-bounds:${node.id}:${node.ratioBp}`);
	}
	walkValidate(node.first, seenNodes, seenChips, violations);
	walkValidate(node.second, seenNodes, seenChips, violations);
}

export function validateTreeInvariants(state: LayoutState): TreeValidationResult {
	const violations: string[] = [];
	const seenNodes = new Set<string>();
	const seenChips = new Set<string>();
	walkValidate(state.root, seenNodes, seenChips, violations);
	const leaves = collectLeaves(state.root);
	if (leaves.length === 0) {
		violations.push("no-leaves");
	}
	if (!leaves.some((l) => l.id === state.focusedPaneId)) {
		violations.push(`invalid-focused-pane:${state.focusedPaneId}`);
	}
	if (state.zoomedPaneId !== null && !leaves.some((l) => l.id === state.zoomedPaneId)) {
		violations.push(`invalid-zoomed-pane:${state.zoomedPaneId}`);
	}
	const leafIds = new Set(leaves.map((l) => l.id));
	for (const id of state.phoneStack) {
		if (!leafIds.has(id)) {
			violations.push(`orphan-phone-stack:${id}`);
		}
	}
	return { ok: violations.length === 0, violations };
}

function mapNode(node: PaneNode, fn: (n: PaneNode) => PaneNode): PaneNode {
	const next = fn(node);
	if (next !== node) return next;
	if (node.type === "leaf") return node;
	const first = mapNode(node.first, fn);
	const second = mapNode(node.second, fn);
	if (first === node.first && second === node.second) return node;
	return { ...node, first, second };
}

function pushPhoneStack(stack: readonly string[], paneId: string): readonly string[] {
	if (stack[stack.length - 1] === paneId) return stack;
	return [...stack, paneId].slice(-32);
}

function prunePhoneStack(stack: readonly string[], validIds: ReadonlySet<string>, fallbackId: string): readonly string[] {
	const filtered: string[] = [];
	for (const id of stack) {
		if (validIds.has(id) && filtered[filtered.length - 1] !== id) {
			filtered.push(id);
		}
	}
	if (filtered.length === 0) return [fallbackId];
	return filtered;
}

function removeLeafFromTree(node: PaneNode, paneId: string): PaneNode | null {
	if (node.type === "leaf") {
		return node.id === paneId ? null : node;
	}
	const first = removeLeafFromTree(node.first, paneId);
	const second = removeLeafFromTree(node.second, paneId);
	if (!first && !second) return null;
	if (!first) return second;
	if (!second) return first;
	if (first === node.first && second === node.second) return node;
	return { ...node, first, second };
}

function normalizeFocusAndStack(
	root: PaneNode,
	desiredFocus: string,
	zoomedPaneId: string | null,
	phoneStack: readonly string[],
	nextId: number,
	recordHistory = false,
): LayoutState {
	const leaves = collectLeaves(root);
	const validIds = new Set(leaves.map((l) => l.id));
	const focusedPaneId = validIds.has(desiredFocus) ? desiredFocus : (leaves[0]?.id ?? "pane-1");
	const nextZoom = zoomedPaneId && validIds.has(zoomedPaneId) ? zoomedPaneId : null;
	const pruned = prunePhoneStack(phoneStack, validIds, focusedPaneId);
	const nextStack = recordHistory ? pushPhoneStack(pruned, focusedPaneId) : pruned;
	return { root, focusedPaneId, zoomedPaneId: nextZoom, phoneStack: nextStack, nextId };
}

function ensureUniqueChipId(root: PaneNode, chip: PaneChip, nextId: number): PaneChip {
	const existing = new Set(collectLeaves(root).flatMap((l) => l.chips.map((c) => c.id)));
	if (!existing.has(chip.id)) return chip;
	return { ...chip, id: `${chip.id}-${nextId}` };
}

export function splitPane(
	state: LayoutState,
	paneId: string,
	axis: PaneAxis,
	chip?: PaneChip,
	ratioBp = DEFAULT_RATIO_BP,
	insertBefore = false,
): LayoutState {
	const target = findLeaf(state.root, paneId);
	if (!target) return state;
	const splitId = `split-${state.nextId}`;
	const newLeafId = `pane-${state.nextId + 1}`;
	const rawChip: PaneChip = chip ?? {
		id: `chip-${state.nextId + 1}`,
		kind: "files",
		title: `Files ${state.nextId}`,
		resourceId: `files-${state.nextId}`,
		closable: true,
	};
	const uniqueChip = ensureUniqueChipId(state.root, rawChip, state.nextId + 1);
	const newLeaf: PaneLeaf = {
		type: "leaf",
		id: newLeafId,
		chips: [uniqueChip],
		activeChipId: uniqueChip.id,
	};
	const splitNode: PaneSplit = {
		type: "split",
		id: splitId,
		axis,
		ratioBp: clampRatioBp(ratioBp),
		first: insertBefore ? newLeaf : target,
		second: insertBefore ? target : newLeaf,
	};
	const root = mapNode(state.root, (n) => (n.id === paneId ? splitNode : n));
	return normalizeFocusAndStack(root, newLeafId, null, state.phoneStack, state.nextId + 2, true);
}

export function addChipToPane(state: LayoutState, paneId: string, chip: PaneChip): LayoutState {
	const target = findLeaf(state.root, paneId);
	if (!target) return state;
	const existingById = target.chips.find((c) => c.id === chip.id);
	if (existingById) {
		return selectChip(state, paneId, existingById.id);
	}
	const uniqueChip = ensureUniqueChipId(state.root, chip, state.nextId);
	const pendingIdx = uniqueChip.pending ? target.chips.findIndex((c) => c.pending) : -1;
	const nextChips =
		pendingIdx >= 0
			? target.chips.map((c, i) => (i === pendingIdx ? uniqueChip : c))
			: [...target.chips, uniqueChip];
	const root = mapNode(state.root, (n) =>
		n.type === "leaf" && n.id === paneId ? { ...n, chips: nextChips, activeChipId: uniqueChip.id } : n,
	);
	return normalizeFocusAndStack(root, paneId, state.zoomedPaneId, state.phoneStack, state.nextId + 1, false);
}

export function selectChip(state: LayoutState, paneId: string, chipId: string): LayoutState {
	const target = findLeaf(state.root, paneId);
	if (!target || !target.chips.some((c) => c.id === chipId)) return state;
	const root = mapNode(state.root, (n) => (n.type === "leaf" && n.id === paneId ? { ...n, activeChipId: chipId } : n));
	return normalizeFocusAndStack(root, paneId, state.zoomedPaneId, state.phoneStack, state.nextId, true);
}

export function reorderChip(state: LayoutState, paneId: string, chipId: string, targetIndex: number): LayoutState {
	const target = findLeaf(state.root, paneId);
	if (!target) return state;
	const fromIdx = target.chips.findIndex((c) => c.id === chipId);
	if (fromIdx < 0) return state;
	const clampedIdx = Math.max(0, Math.min(target.chips.length - 1, targetIndex));
	if (fromIdx === clampedIdx) return state;
	const nextChips = [...target.chips];
	const [moved] = nextChips.splice(fromIdx, 1);
	if (!moved) return state;
	nextChips.splice(clampedIdx, 0, moved);
	const root = mapNode(state.root, (n) => (n.type === "leaf" && n.id === paneId ? { ...n, chips: nextChips } : n));
	return { ...state, root };
}

export function moveChip(
	state: LayoutState,
	fromPaneId: string,
	chipId: string,
	toPaneId: string,
	dropZone: DropZone = "center",
): MoveChipResult {
	const source = findLeaf(state.root, fromPaneId);
	const target = findLeaf(state.root, toPaneId);
	if (!source || !target) {
		return { state, ok: false, reason: "Source or target pane does not exist." };
	}
	const chip = source.chips.find((c) => c.id === chipId);
	if (!chip) {
		return { state, ok: false, reason: "Chip does not exist in source pane." };
	}
	if (fromPaneId === toPaneId) {
		if (dropZone === "center" || source.chips.length <= 1) {
			return { state, ok: false, reason: "Impossible drop: cannot split a pane with its only chip onto itself." };
		}
	}
	const remainingSourceChips = source.chips.filter((c) => c.id !== chipId);
	let root = state.root;
	let nextId = state.nextId;
	let focusId = toPaneId;

	if (dropZone === "center") {
		root = mapNode(root, (n) => {
			if (n.type !== "leaf") return n;
			if (n.id === fromPaneId) {
				const nextActive = n.activeChipId === chipId ? (remainingSourceChips[0]?.id ?? null) : n.activeChipId;
				return { ...n, chips: remainingSourceChips, activeChipId: nextActive };
			}
			if (n.id === toPaneId) {
				return { ...n, chips: [...n.chips, chip], activeChipId: chip.id };
			}
			return n;
		});
	} else {
		const axis: PaneAxis = dropZone === "left" || dropZone === "right" ? "horizontal" : "vertical";
		const insertBefore = dropZone === "left" || dropZone === "top";
		const splitId = `split-${nextId}`;
		const newLeafId = `pane-${nextId + 1}`;
		nextId += 2;
		focusId = newLeafId;
		const newLeaf: PaneLeaf = { type: "leaf", id: newLeafId, chips: [chip], activeChipId: chip.id };
		root = mapNode(root, (n) => {
			if (n.type !== "leaf") return n;
			if (n.id === fromPaneId && n.id === toPaneId) {
				const updatedSource: PaneLeaf = {
					...n,
					chips: remainingSourceChips,
					activeChipId: n.activeChipId === chipId ? (remainingSourceChips[0]?.id ?? null) : n.activeChipId,
				};
				return {
					type: "split",
					id: splitId,
					axis,
					ratioBp: DEFAULT_RATIO_BP,
					first: insertBefore ? newLeaf : updatedSource,
					second: insertBefore ? updatedSource : newLeaf,
				};
			}
			if (n.id === fromPaneId) {
				const nextActive = n.activeChipId === chipId ? (remainingSourceChips[0]?.id ?? null) : n.activeChipId;
				return { ...n, chips: remainingSourceChips, activeChipId: nextActive };
			}
			if (n.id === toPaneId) {
				return {
					type: "split",
					id: splitId,
					axis,
					ratioBp: DEFAULT_RATIO_BP,
					first: insertBefore ? newLeaf : n,
					second: insertBefore ? n : newLeaf,
				};
			}
			return n;
		});
	}

	if (remainingSourceChips.length === 0 && fromPaneId !== toPaneId) {
		const collapsed = removeLeafFromTree(root, fromPaneId);
		if (collapsed) root = collapsed;
	}
	return {
		state: normalizeFocusAndStack(root, focusId, null, state.phoneStack, nextId, true),
		ok: true,
	};
}

export function resizeSplit(
	state: LayoutState,
	splitId: string,
	nextRatioBp: number,
	containerPx?: number,
): LayoutState {
	if (!findSplit(state.root, splitId)) return state;
	const clamped = clampRatioBp(nextRatioBp, containerPx);
	const root = mapNode(state.root, (n) => (n.type === "split" && n.id === splitId ? { ...n, ratioBp: clamped } : n));
	return { ...state, root };
}

export function closeChip(state: LayoutState, paneId: string, chipId: string): LayoutState {
	const target = findLeaf(state.root, paneId);
	if (!target) return state;
	const idx = target.chips.findIndex((c) => c.id === chipId);
	if (idx < 0) return state;
	const chip = target.chips[idx];
	if (!chip || !chip.closable) return state;
	const remaining = target.chips.filter((c) => c.id !== chipId);
	if (remaining.length === 0) {
		return closePane(state, paneId);
	}
	const nextActive =
		target.activeChipId === chipId
			? (remaining[Math.min(idx, remaining.length - 1)]?.id ?? null)
			: target.activeChipId;
	const root = mapNode(state.root, (n) =>
		n.type === "leaf" && n.id === paneId ? { ...n, chips: remaining, activeChipId: nextActive } : n,
	);
	return normalizeFocusAndStack(root, state.focusedPaneId, state.zoomedPaneId, state.phoneStack, state.nextId, false);
}

export function closePane(state: LayoutState, paneId: string): LayoutState {
	const leaves = collectLeaves(state.root);
	if (leaves.length <= 1) return state;
	const target = findLeaf(state.root, paneId);
	if (!target) return state;
	const collapsed = removeLeafFromTree(state.root, paneId);
	if (!collapsed) return state;
	const remainingLeaves = collectLeaves(collapsed);
	const nextFocus = state.focusedPaneId === paneId ? (remainingLeaves[0]?.id ?? "") : state.focusedPaneId;
	return normalizeFocusAndStack(collapsed, nextFocus, state.zoomedPaneId, state.phoneStack, state.nextId, false);
}

export function recoverDeletedPane(state: LayoutState, deletedPaneId: string): LayoutState {
	if (!findLeaf(state.root, deletedPaneId)) {
		return normalizeFocusAndStack(state.root, state.focusedPaneId, state.zoomedPaneId, state.phoneStack, state.nextId, false);
	}
	const leaves = collectLeaves(state.root);
	if (leaves.length <= 1) {
		return createInitialLayout();
	}
	return closePane(state, deletedPaneId);
}

export function focusPane(state: LayoutState, paneId: string, recordPhoneHistory = true): LayoutState {
	if (!findLeaf(state.root, paneId)) return state;
	return normalizeFocusAndStack(state.root, paneId, state.zoomedPaneId, state.phoneStack, state.nextId, recordPhoneHistory);
}

export function computePaneRects(
	node: PaneNode,
	bounds: PaneRect = { x: 0, y: 0, width: 1000, height: 1000 },
): ReadonlyMap<string, PaneRect> {
	const map = new Map<string, PaneRect>();
	const visit = (n: PaneNode, r: PaneRect): void => {
		if (n.type === "leaf") {
			map.set(n.id, r);
			return;
		}
		const frac = clampRatioBp(n.ratioBp) / 10000;
		if (n.axis === "horizontal") {
			const w1 = r.width * frac;
			visit(n.first, { x: r.x, y: r.y, width: w1, height: r.height });
			visit(n.second, { x: r.x + w1, y: r.y, width: r.width - w1, height: r.height });
		} else {
			const h1 = r.height * frac;
			visit(n.first, { x: r.x, y: r.y, width: r.width, height: h1 });
			visit(n.second, { x: r.x, y: r.y + h1, width: r.width, height: r.height - h1 });
		}
	};
	visit(node, bounds);
	return map;
}

export function focusAdjacentPane(state: LayoutState, direction: FocusDirection): LayoutState {
	const rects = computePaneRects(state.root);
	const current = rects.get(state.focusedPaneId);
	if (!current) return state;
	const cx = current.x + current.width / 2;
	const cy = current.y + current.height / 2;
	let bestId: string | null = null;
	let bestScore = Number.POSITIVE_INFINITY;
	for (const [id, r] of rects.entries()) {
		if (id === state.focusedPaneId) continue;
		const rx = r.x + r.width / 2;
		const ry = r.y + r.height / 2;
		const dx = rx - cx;
		const dy = ry - cy;
		const valid =
			(direction === "left" && dx < -1) ||
			(direction === "right" && dx > 1) ||
			(direction === "up" && dy < -1) ||
			(direction === "down" && dy > 1);
		if (!valid) continue;
		const primary = direction === "left" || direction === "right" ? Math.abs(dx) : Math.abs(dy);
		const secondary = direction === "left" || direction === "right" ? Math.abs(dy) : Math.abs(dx);
		const score = primary + secondary * 2;
		if (score < bestScore) {
			bestScore = score;
			bestId = id;
		}
	}
	return bestId ? focusPane(state, bestId, true) : state;
}

export function cycleChip(state: LayoutState, delta: 1 | -1): LayoutState {
	const leaf = findLeaf(state.root, state.focusedPaneId);
	if (!leaf || leaf.chips.length <= 1) return state;
	const idx = Math.max(0, leaf.chips.findIndex((c) => c.id === leaf.activeChipId));
	const nextIdx = (idx + delta + leaf.chips.length) % leaf.chips.length;
	const nextChip = leaf.chips[nextIdx];
	return nextChip ? selectChip(state, leaf.id, nextChip.id) : state;
}

export function selectChipByIndex(state: LayoutState, oneBasedIndex: number): LayoutState {
	const leaf = findLeaf(state.root, state.focusedPaneId);
	if (!leaf || oneBasedIndex < 1 || oneBasedIndex > leaf.chips.length) return state;
	const chip = leaf.chips[oneBasedIndex - 1];
	return chip ? selectChip(state, leaf.id, chip.id) : state;
}

export function toggleZoomPane(state: LayoutState, paneId = state.focusedPaneId): LayoutState {
	if (!findLeaf(state.root, paneId)) return state;
	return {
		...state,
		zoomedPaneId: state.zoomedPaneId === paneId ? null : paneId,
	};
}

export function phoneNavigateToPane(state: LayoutState, paneId: string): LayoutState {
	if (!findLeaf(state.root, paneId)) return state;
	return focusPane(state, paneId, true);
}

export function phoneBack(state: LayoutState): PhoneBackResult {
	const leaves = collectLeaves(state.root);
	const validIds = new Set(leaves.map((l) => l.id));
	const clean = prunePhoneStack(state.phoneStack, validIds, state.focusedPaneId);
	if (clean.length < 2) {
		return { state: { ...state, phoneStack: clean }, restoredPaneId: null };
	}
	const nextStack = clean.slice(0, -1);
	const restoredPaneId = nextStack[nextStack.length - 1] ?? null;
	if (!restoredPaneId || !validIds.has(restoredPaneId)) {
		return { state: { ...state, phoneStack: clean }, restoredPaneId: null };
	}
	return {
		state: {
			...state,
			focusedPaneId: restoredPaneId,
			phoneStack: nextStack,
		},
		restoredPaneId,
	};
}

export function buildDeviceLayoutKey(deviceId: string, workspaceId: string, isPhone: boolean): string {
	return `roam.layout.v1:${deviceId}:${workspaceId}:${isPhone ? "phone" : "desktop"}`;
}

export function serializeLayout(state: LayoutState): string {
	return JSON.stringify(state);
}

const VALID_CHIP_KINDS: Readonly<Record<string, PaneChipKind>> = {
	chat: "chat",
	files: "files",
	session: "session",
	settings: "settings",
	preview: "preview",
};

export function parseChipKind(raw: unknown): PaneChipKind {
	if (typeof raw !== "string") return "chat";
	return VALID_CHIP_KINDS[raw] ?? "chat";
}

function asNonEmptyString(value: unknown, fallback: string): string {
	return typeof value === "string" && value.length > 0 ? value : fallback;
}

function asBool(value: unknown, fallback: boolean): boolean {
	return typeof value === "boolean" ? value : fallback;
}

export function repairChip(raw: unknown, seenChips: Set<string>): PaneChip | null {
	if (!raw || typeof raw !== "object") return null;
	const obj = raw as Record<string, unknown>;
	const id = asNonEmptyString(obj.id, "");
	if (!id || seenChips.has(id)) return null;
	seenChips.add(id);
	return {
		id,
		kind: parseChipKind(obj.kind),
		title: asNonEmptyString(obj.title, "Pane"),
		resourceId: asNonEmptyString(obj.resourceId, id),
		closable: asBool(obj.closable, true),
		pending: typeof obj.pending === "boolean" ? obj.pending : undefined,
		badge: typeof obj.badge === "string" ? obj.badge : undefined,
	};
}

function repairLeaf(id: string, obj: Record<string, unknown>, seenChips: Set<string>): PaneLeaf | null {
	const rawChips = Array.isArray(obj.chips) ? obj.chips : [];
	const chips = rawChips.map((item) => repairChip(item, seenChips)).filter((c): c is PaneChip => c !== null);
	if (chips.length === 0) return null;
	const requested = typeof obj.activeChipId === "string" ? obj.activeChipId : null;
	const activeChipId = requested && chips.some((c) => c.id === requested) ? requested : (chips[0]?.id ?? null);
	return { type: "leaf", id, chips, activeChipId };
}

function repairNode(raw: unknown, seenNodes: Set<string>, seenChips: Set<string>): PaneNode | null {
	if (!raw || typeof raw !== "object") return null;
	const obj = raw as Record<string, unknown>;
	const id = asNonEmptyString(obj.id, "");
	if (!id || seenNodes.has(id)) return null;
	seenNodes.add(id);
	if (obj.type === "leaf") return repairLeaf(id, obj, seenChips);
	if (obj.type !== "split") return null;
	const first = repairNode(obj.first, seenNodes, seenChips);
	const second = repairNode(obj.second, seenNodes, seenChips);
	if (!first || !second) return first ?? second;
	return {
		type: "split",
		id,
		axis: obj.axis === "vertical" ? "vertical" : "horizontal",
		ratioBp: clampRatioBp(typeof obj.ratioBp === "number" ? obj.ratioBp : DEFAULT_RATIO_BP),
		first,
		second,
	};
}

export function deserializeLayout(raw: string | null, fallbackChips?: readonly PaneChip[]): LayoutState {
	if (!raw) return createInitialLayout(fallbackChips);
	try {
		const parsed = JSON.parse(raw) as Record<string, unknown>;
		const root = repairNode(parsed.root, new Set(), new Set());
		if (!root) return createInitialLayout(fallbackChips);
		const leaves = collectLeaves(root);
		const desiredFocus = asNonEmptyString(parsed.focusedPaneId, leaves[0]?.id ?? "pane-1");
		const zoomed = typeof parsed.zoomedPaneId === "string" ? parsed.zoomedPaneId : null;
		const rawStack = Array.isArray(parsed.phoneStack)
			? parsed.phoneStack.filter((x): x is string => typeof x === "string")
			: [];
		const nextId =
			typeof parsed.nextId === "number" && Number.isFinite(parsed.nextId) && parsed.nextId >= 2
				? Math.floor(parsed.nextId)
				: leaves.length * 2 + 2;
		return normalizeFocusAndStack(root, desiredFocus, zoomed, rawStack, nextId, false);
	} catch {
		return createInitialLayout(fallbackChips);
	}
}
