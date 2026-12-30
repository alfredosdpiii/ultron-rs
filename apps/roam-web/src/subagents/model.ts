export type ChildState = "running" | "completed" | "failed" | "timed_out" | "cancelled";

export type ChildLineage = {
	readonly rootSessionId: string;
	readonly parentSessionId: string;
	readonly ancestors: readonly string[];
	readonly depth: number;
	readonly maxDepth: number;
	readonly forkedFromEntryId?: string;
};

export type ChildResultRef = {
	readonly resultId: string;
	readonly childId: string;
	readonly childSessionId: string;
	readonly status: ChildState;
	readonly summary: string;
	readonly outputRef?: string;
	readonly error?: string;
	readonly finishedAtMs: number;
	readonly elapsedMs: number;
};

export type ChildHandle = {
	readonly childId: string;
	readonly childSessionId: string;
	readonly parentSessionId: string;
	readonly name: string;
	readonly task: string;
	readonly depth: number;
	readonly maxDepth: number;
	readonly scopeGrants: readonly string[];
	readonly parentGrants: readonly string[];
	readonly leaseEpoch: number;
	readonly state: ChildState;
	readonly resultRef?: ChildResultRef;
	readonly lineage: ChildLineage;
	readonly createdAtMs: number;
	readonly updatedAtMs: number;
	readonly deadlineMs?: number;
	readonly progressNote?: string;
	readonly costNotice: string;
	readonly activeToolCall?: string;
	readonly collectCount: number;
};

export type ChildrenStatusView = {
	readonly totalChildren: number;
	readonly activeRunning: number;
	readonly activeTasks: number;
	readonly orphanRunning: number;
};

export type SubagentsPaneState = {
	readonly parentSessionId: string;
	readonly activePaneId: "main" | string;
	readonly children: readonly ChildHandle[];
	readonly status: ChildrenStatusView;
	readonly terminalTransitions: Readonly<Record<string, number>>;
};

export function isTerminalState(state: ChildState): boolean {
	return state !== "running";
}

export function createSubagentsState(parentSessionId: string): SubagentsPaneState {
	return {
		parentSessionId,
		activePaneId: "main",
		children: [],
		status: { totalChildren: 0, activeRunning: 0, activeTasks: 0, orphanRunning: 0 },
		terminalTransitions: {},
	};
}

export function applyChildStarted(state: SubagentsPaneState, child: ChildHandle): SubagentsPaneState {
	const existingIdx = state.children.findIndex((c) => c.childId === child.childId);
	const children =
		existingIdx >= 0
			? state.children.map((c, idx) => (idx === existingIdx ? child : c))
			: [...state.children, child];
	const activeRunning = children.filter((c) => c.state === "running").length;
	return {
		...state,
		children,
		status: {
			...state.status,
			totalChildren: children.length,
			activeRunning,
		},
	};
}

export function applyChildrenSnapshot(
	state: SubagentsPaneState,
	children: readonly ChildHandle[],
	status: ChildrenStatusView,
): SubagentsPaneState {
	const prevById = new Map(state.children.map((c) => [c.childId, c]));
	const transitions: Record<string, number> = { ...state.terminalTransitions };

	const deduped = new Map<string, ChildHandle>();
	for (const child of children) {
		deduped.set(child.childId, child);
	}
	for (const child of deduped.values()) {
		const prev = prevById.get(child.childId);
		const becameTerminal = isTerminalState(child.state) && (!prev || !isTerminalState(prev.state));
		if (becameTerminal) {
			transitions[child.childId] = (transitions[child.childId] ?? 0) + 1;
		}
	}

	const nextChildren = Array.from(deduped.values()).sort(
		(a, b) => a.createdAtMs - b.createdAtMs || a.childId.localeCompare(b.childId),
	);
	const activePaneStillExists =
		state.activePaneId === "main" || nextChildren.some((c) => c.childId === state.activePaneId);

	return {
		...state,
		activePaneId: activePaneStillExists ? state.activePaneId : "main",
		children: nextChildren,
		status,
		terminalTransitions: transitions,
	};
}

export function selectPane(state: SubagentsPaneState, paneId: "main" | string): SubagentsPaneState {
	if (paneId === "main") {
		return { ...state, activePaneId: "main" };
	}
	if (!state.children.some((c) => c.childId === paneId)) {
		return { ...state, activePaneId: "main" };
	}
	return { ...state, activePaneId: paneId };
}

export function formatElapsedMs(ms: number): string {
	const safe = Math.max(0, Math.floor(ms));
	if (safe < 1000) return `${safe}ms`;
	const secs = safe / 1000;
	if (secs < 60) return `${secs.toFixed(1)}s`;
	const mins = Math.floor(secs / 60);
	const rem = Math.floor(secs % 60);
	return `${mins}m ${rem}s`;
}

export function summarizeInheritedPermissions(child: ChildHandle): string {
	const granted = child.scopeGrants.length > 0 ? child.scopeGrants.join(", ") : "none (isolated)";
	return `${child.scopeGrants.length}/${child.parentGrants.length} parent grants: ${granted}`;
}
