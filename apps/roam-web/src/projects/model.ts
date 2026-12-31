export const CODING_WORKSPACE_KIND = "pi.coding.workspace";
export const CODING_PROJECT_KIND = "pi.coding.project";

export type PresenceStatus = "active" | "idle" | "typing";

export type PresenceBadge = {
	readonly viewerId: string;
	readonly name: string;
	readonly status: PresenceStatus;
	readonly projectId: string;
	readonly sessionId: string | null;
	readonly paneId: string;
	readonly lastSeenMs: number;
};

export type ProjectSession = {
	readonly id: string;
	readonly projectId: string;
	readonly title: string;
	readonly status: "idle" | "running" | "error";
	readonly updatedAtMs: number;
	readonly pinned: boolean;
	readonly unread: boolean;
};

export type ProjectSettings = {
	readonly startFolder: string;
	readonly machine: string;
	readonly defaultModel: string;
	readonly isPrivate: boolean;
	readonly allowMakeProjects: boolean;
};

export type CodingProject = {
	readonly id: string;
	readonly workspaceId: string;
	readonly kind: typeof CODING_PROJECT_KIND;
	readonly name: string;
	readonly orderIndex: number;
	readonly archived: boolean;
	readonly pinned: boolean;
	readonly folded: boolean;
	readonly settings: ProjectSettings;
	readonly sessions: readonly ProjectSession[];
};

export type CodingWorkspaceState = {
	readonly workspaceId: string;
	readonly workspaceKind: typeof CODING_WORKSPACE_KIND;
	readonly deviceId: string;
	readonly projects: readonly CodingProject[];
	readonly activeProjectId: string | null;
	readonly activeSessionId: string | null;
	readonly presence: readonly PresenceBadge[];
	readonly connected: boolean;
	readonly revision: number;
	readonly notice: string | null;
};

export type OrderedRail = {
	readonly pinnedSessions: readonly ProjectSession[];
	readonly activeProjects: readonly CodingProject[];
	readonly archivedProjects: readonly CodingProject[];
};

export type CodingRouteResolution = {
	readonly projectId: string | null;
	readonly sessionId: string | null;
	readonly paneId: string | null;
	readonly recovered: boolean;
	readonly notice: string | null;
};

const DEFAULT_NOW_MS = 1798642884000;

const DEFAULT_PRESENCE: readonly PresenceBadge[] = [
	{
		viewerId: "viewer-owner",
		name: "Owner",
		status: "active",
		projectId: "proj-roam",
		sessionId: "sess-layout",
		paneId: "pane-1",
		lastSeenMs: DEFAULT_NOW_MS,
	},
	{
		viewerId: "viewer-peer",
		name: "Alex",
		status: "typing",
		projectId: "proj-roam",
		sessionId: "sess-layout",
		paneId: "pane-2",
		lastSeenMs: DEFAULT_NOW_MS - 1200,
	},
];

const DEFAULT_PROJECTS: readonly CodingProject[] = [
	{
		id: "proj-roam",
		workspaceId: "ws-coding-main",
		kind: CODING_PROJECT_KIND,
		name: "Ultron Roam",
		orderIndex: 0,
		archived: false,
		pinned: true,
		folded: false,
		settings: {
			startFolder: "/workspace/ultron-roam",
			machine: "This device",
			defaultModel: "gemini-2.5-pro",
			isPrivate: false,
			allowMakeProjects: true,
		},
		sessions: [
			{
				id: "sess-layout",
				projectId: "proj-roam",
				title: "Pane layout & coding rail",
				status: "running",
				updatedAtMs: DEFAULT_NOW_MS,
				pinned: true,
				unread: false,
			},
			{
				id: "sess-files",
				projectId: "proj-roam",
				title: "Files explorer polish",
				status: "idle",
				updatedAtMs: DEFAULT_NOW_MS - 60000,
				pinned: false,
				unread: true,
			},
		],
	},
	{
		id: "proj-empty",
		workspaceId: "ws-coding-main",
		kind: CODING_PROJECT_KIND,
		name: "Sandbox",
		orderIndex: 1,
		archived: false,
		pinned: false,
		folded: false,
		settings: {
			startFolder: "/workspace/sandbox",
			machine: "This device",
			defaultModel: "gemini-2.5-flash",
			isPrivate: true,
			allowMakeProjects: false,
		},
		sessions: [],
	},
	{
		id: "proj-archived",
		workspaceId: "ws-coding-main",
		kind: CODING_PROJECT_KIND,
		name: "Legacy Archive",
		orderIndex: 2,
		archived: true,
		pinned: false,
		folded: true,
		settings: {
			startFolder: "/workspace/legacy",
			machine: "This device",
			defaultModel: "gemini-2.5-flash",
			isPrivate: false,
			allowMakeProjects: false,
		},
		sessions: [
			{
				id: "sess-old",
				projectId: "proj-archived",
				title: "Old migration",
				status: "idle",
				updatedAtMs: DEFAULT_NOW_MS - 86400000,
				pinned: false,
				unread: false,
			},
		],
	},
];

export function createDefaultCodingWorkspace(deviceId = "device-local"): CodingWorkspaceState {
	return {
		workspaceId: "ws-coding-main",
		workspaceKind: CODING_WORKSPACE_KIND,
		deviceId,
		activeProjectId: "proj-roam",
		activeSessionId: "sess-layout",
		connected: true,
		revision: 1,
		notice: null,
		presence: DEFAULT_PRESENCE,
		projects: DEFAULT_PROJECTS,
	};
}

export function orderRail(projects: readonly CodingProject[]): OrderedRail {
	const activeProjects = projects
		.filter((p) => !p.archived)
		.slice()
		.sort((a, b) => {
			if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
			if (a.orderIndex !== b.orderIndex) return a.orderIndex - b.orderIndex;
			return a.name.localeCompare(b.name);
		});
	const archivedProjects = projects
		.filter((p) => p.archived)
		.slice()
		.sort((a, b) => a.orderIndex - b.orderIndex || a.name.localeCompare(b.name));
	const pinnedSessions = activeProjects
		.flatMap((p) => p.sessions.filter((s) => s.pinned))
		.sort((a, b) => b.updatedAtMs - a.updatedAtMs);
	return { pinnedSessions, activeProjects, archivedProjects };
}

export function toggleProjectFold(state: CodingWorkspaceState, projectId: string): CodingWorkspaceState {
	return {
		...state,
		projects: state.projects.map((p) => (p.id === projectId ? { ...p, folded: !p.folded } : p)),
	};
}

export function toggleProjectPin(state: CodingWorkspaceState, projectId: string): CodingWorkspaceState {
	return {
		...state,
		projects: state.projects.map((p) => (p.id === projectId ? { ...p, pinned: !p.pinned } : p)),
	};
}

export function toggleSessionPin(state: CodingWorkspaceState, projectId: string, sessionId: string): CodingWorkspaceState {
	return {
		...state,
		projects: state.projects.map((p) =>
			p.id !== projectId
				? p
				: {
						...p,
						sessions: p.sessions.map((s) => (s.id === sessionId ? { ...s, pinned: !s.pinned } : s)),
					},
		),
	};
}

export function reorderProject(state: CodingWorkspaceState, projectId: string, nextOrderIndex: number): CodingWorkspaceState {
	const active = state.projects.filter((p) => !p.archived).sort((a, b) => a.orderIndex - b.orderIndex);
	const fromIdx = active.findIndex((p) => p.id === projectId);
	if (fromIdx < 0) return state;
	const clamped = Math.max(0, Math.min(active.length - 1, nextOrderIndex));
	const reordered = [...active];
	const [moved] = reordered.splice(fromIdx, 1);
	if (!moved) return state;
	reordered.splice(clamped, 0, moved);
	const indexMap = new Map(reordered.map((p, idx) => [p.id, idx]));
	return {
		...state,
		projects: state.projects.map((p) => {
			const next = indexMap.get(p.id);
			return next === undefined ? p : { ...p, orderIndex: next };
		}),
	};
}

export function updateProjectSettings(
	state: CodingWorkspaceState,
	projectId: string,
	patch: Partial<ProjectSettings>,
): CodingWorkspaceState {
	return {
		...state,
		revision: state.revision + 1,
		projects: state.projects.map((p) =>
			p.id === projectId ? { ...p, settings: { ...p.settings, ...patch } } : p,
		),
	};
}

export function archiveProject(state: CodingWorkspaceState, projectId: string): CodingWorkspaceState {
	const projects = state.projects.map((p) =>
		p.id === projectId ? { ...p, archived: true, pinned: false } : p,
	);
	const nextActive =
		state.activeProjectId === projectId
			? (projects.find((p) => !p.archived)?.id ?? null)
			: state.activeProjectId;
	const nextProject = projects.find((p) => p.id === nextActive) ?? null;
	return {
		...state,
		projects,
		activeProjectId: nextActive,
		activeSessionId: nextProject?.sessions[0]?.id ?? null,
		notice: state.activeProjectId === projectId ? `Archived project "${projectId}"; switched to active workspace.` : state.notice,
	};
}

export function createSessionInProject(
	state: CodingWorkspaceState,
	projectId: string,
	title: string,
	nowMs = Date.now(),
): CodingWorkspaceState {
	const target = state.projects.find((p) => p.id === projectId && !p.archived);
	if (!target) return state;
	const sessionId = `sess-${projectId}-${target.sessions.length + 1}`;
	const trimmed = title.trim() || `Session ${target.sessions.length + 1}`;
	const session: ProjectSession = {
		id: sessionId,
		projectId,
		title: trimmed,
		status: "idle",
		updatedAtMs: nowMs,
		pinned: false,
		unread: false,
	};
	return {
		...state,
		revision: state.revision + 1,
		activeProjectId: projectId,
		activeSessionId: sessionId,
		projects: state.projects.map((p) =>
			p.id === projectId ? { ...p, folded: false, sessions: [session, ...p.sessions] } : p,
		),
	};
}

const FULL_CODING_ROUTE_RE = /^\/coding\/projects\/(?<projectId>[a-zA-Z0-9._-]+)\/sessions\/(?<sessionId>[a-zA-Z0-9._-]+)$/;
const PROJECT_CODING_ROUTE_RE = /^\/coding\/projects\/(?<projectId>[a-zA-Z0-9._-]+)$/;

export function parseCodingPath(path: string, search = ""): {
	readonly projectId: string | null;
	readonly sessionId: string | null;
	readonly paneId: string | null;
} {
	const normalized = path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
	const paneId = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search).get("pane");
	const fullGroups = FULL_CODING_ROUTE_RE.exec(normalized)?.groups;
	if (fullGroups?.projectId && fullGroups.sessionId) {
		return { projectId: fullGroups.projectId, sessionId: fullGroups.sessionId, paneId };
	}
	const projGroups = PROJECT_CODING_ROUTE_RE.exec(normalized)?.groups;
	if (projGroups?.projectId) {
		return { projectId: projGroups.projectId, sessionId: null, paneId };
	}
	return { projectId: null, sessionId: null, paneId };
}

function firstSessionId(project: CodingProject | null): string | null {
	if (!project || project.sessions.length === 0) return null;
	return project.sessions[0]?.id ?? null;
}

function resolveProjectSession(
	project: CodingProject,
	requestedSessionId: string | null,
	paneId: string | null,
): CodingRouteResolution {
	if (!requestedSessionId) {
		return { projectId: project.id, sessionId: firstSessionId(project), paneId, recovered: false, notice: null };
	}
	if (project.sessions.some((s) => s.id === requestedSessionId)) {
		return { projectId: project.id, sessionId: requestedSessionId, paneId, recovered: false, notice: null };
	}
	return {
		projectId: project.id,
		sessionId: firstSessionId(project),
		paneId,
		recovered: true,
		notice: `Session "${requestedSessionId}" was deleted; showing ${project.name}.`,
	};
}

export function resolveCodingRoute(
	state: CodingWorkspaceState,
	path: string,
	search = "",
): CodingRouteResolution {
	const parsed = parseCodingPath(path, search);
	const fallback = orderRail(state.projects).activeProjects[0] ?? null;
	const fallbackId = fallback ? fallback.id : null;
	const fallbackName = fallback ? fallback.name : "workspace";

	if (!parsed.projectId) {
		const target = state.projects.find((p) => p.id === state.activeProjectId && !p.archived) ?? fallback;
		return {
			projectId: target ? target.id : null,
			sessionId: firstSessionId(target),
			paneId: parsed.paneId,
			recovered: false,
			notice: null,
		};
	}

	const found = state.projects.find((p) => p.id === parsed.projectId);
	if (!found || found.archived) {
		const notice = !found
			? `Place "${parsed.projectId}" was removed; restored ${fallbackName}.`
			: `Project "${found.name}" is archived; restored ${fallbackName}.`;
		return { projectId: fallbackId, sessionId: firstSessionId(fallback), paneId: null, recovered: true, notice };
	}
	return resolveProjectSession(found, parsed.sessionId, parsed.paneId);
}

export function formatCodingRouteUrl(projectId: string | null, sessionId?: string | null, paneId?: string | null): string {
	let base = "/coding";
	if (projectId) {
		base = `/coding/projects/${encodeURIComponent(projectId)}`;
		if (sessionId) {
			base += `/sessions/${encodeURIComponent(sessionId)}`;
		}
	}
	return paneId ? `${base}?pane=${encodeURIComponent(paneId)}` : base;
}

export function applyReconnectSync(
	state: CodingWorkspaceState,
	incoming: {
		readonly projects: readonly CodingProject[];
		readonly presence: readonly PresenceBadge[];
		readonly revision: number;
	},
): CodingWorkspaceState {
	if (incoming.revision < state.revision) return state;
	const activeStillValid = incoming.projects.some((p) => p.id === state.activeProjectId && !p.archived);
	const fallback = orderRail(incoming.projects).activeProjects[0] ?? null;
	const nextProjectId = activeStillValid ? state.activeProjectId : (fallback?.id ?? null);
	const nextProject = incoming.projects.find((p) => p.id === nextProjectId) ?? null;
	const sessionStillValid = Boolean(nextProject?.sessions.some((s) => s.id === state.activeSessionId));
	return {
		...state,
		connected: true,
		revision: incoming.revision,
		projects: incoming.projects,
		presence: incoming.presence,
		activeProjectId: nextProjectId,
		activeSessionId: sessionStillValid ? state.activeSessionId : (nextProject?.sessions[0]?.id ?? null),
		notice: activeStillValid ? null : "Workspace updated after reconnect; switched to an active project.",
	};
}

export function mergeSimultaneousViewerPresence(
	state: CodingWorkspaceState,
	badge: PresenceBadge,
): CodingWorkspaceState {
	const others = state.presence.filter((p) => p.viewerId !== badge.viewerId);
	return {
		...state,
		presence: [...others, badge].sort((a, b) => a.viewerId.localeCompare(b.viewerId)),
	};
}

export function presenceForProject(presence: readonly PresenceBadge[], projectId: string): readonly PresenceBadge[] {
	return presence.filter((p) => p.projectId === projectId);
}
