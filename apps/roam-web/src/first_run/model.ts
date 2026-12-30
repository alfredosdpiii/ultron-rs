import type { ObjectSummary, PluginOffer } from "../frame/model.ts";

export type OnboardingStep =
	| "welcome"
	| "choose_provider"
	| "create_project"
	| "first_session"
	| "complete"
	| "skipped";

export type ActiveTourStep = "welcome" | "choose_provider" | "create_project" | "first_session";
export type UserProfileRole = "owner" | "invitee";
export type ProviderStatus = "online" | "offline";
export type LandingSurface = "owner_tour" | "owner_home" | "invitee_home";

export type FirstRunState = {
	readonly role: UserProfileRole;
	readonly step: OnboardingStep;
	readonly resumeStep: ActiveTourStep;
	readonly selectedProviderId: string | null;
	readonly selectedModelId: string | null;
	readonly providerStatus: ProviderStatus;
	readonly providerError: string | null;
	readonly popupDenied: boolean;
	readonly projectId: string | null;
	readonly projectName: string | null;
	readonly sessionId: string | null;
	readonly firstMessageSent: boolean;
	readonly replyReceived: boolean;
	readonly zeroProviderHandled: boolean;
	readonly projectCreateCount: number;
	readonly sessionCreateCount: number;
	readonly staleNotice: string | null;
	readonly lastUpdatedMs: number;
};

export type ServerFacts = {
	readonly role: UserProfileRole;
	readonly providerIds: readonly string[];
	readonly projectIds: readonly string[];
	readonly sessionIds: readonly string[];
};

export type FirstRunEvent =
	| { readonly type: "START_TOUR" }
	| { readonly type: "SELECT_PROVIDER"; readonly providerId: string; readonly modelId?: string }
	| { readonly type: "PROVIDER_OFFLINE"; readonly error: string }
	| { readonly type: "RETRY_PROVIDER" }
	| { readonly type: "POPUP_DENIED" }
	| { readonly type: "CLEAR_POPUP_DENIED" }
	| { readonly type: "CREATE_PROJECT"; readonly projectId: string; readonly projectName: string }
	| { readonly type: "CREATE_SESSION"; readonly sessionId: string }
	| { readonly type: "SEND_FIRST_MESSAGE" }
	| { readonly type: "RECEIVE_REPLY" }
	| { readonly type: "SKIP_TOUR" }
	| { readonly type: "RESUME_TOUR" }
	| { readonly type: "REMOVE_PROVIDER"; readonly providerId: string }
	| { readonly type: "REMOVE_PROJECT"; readonly projectId: string }
	| { readonly type: "REMOVE_SESSION"; readonly sessionId: string }
	| { readonly type: "SWITCH_ROLE"; readonly role: UserProfileRole };

export type HomeAppTile = {
	readonly id: string;
	readonly title: string;
	readonly description: string;
	readonly href: string;
	readonly pluginId: string;
	readonly enabled: boolean;
	readonly available: boolean;
};

export type HomeProjectTile = {
	readonly id: string;
	readonly name: string;
	readonly kind: string;
	readonly href: string;
	readonly archived: boolean;
};

export type DeserializeResult =
	| { readonly ok: true; readonly state: FirstRunState }
	| { readonly ok: false; readonly reason: string };

const STORAGE_KEY = "roam.first_run.state.v1";

const OWNER_TOUR_STEPS: ReadonlySet<OnboardingStep> = new Set([
	"welcome",
	"choose_provider",
	"create_project",
	"first_session",
]);

const ALL_STEPS: ReadonlySet<string> = new Set([
	"welcome",
	"choose_provider",
	"create_project",
	"first_session",
	"complete",
	"skipped",
]);

const BASE_APP_ROUTES: Readonly<Record<string, string>> = {
	"pi.chrome": "/plugins",
	"pi.things": "/settings",
	"pi.coding": "/coding",
	"pi.home": "/home",
	"pi.onboarding": "/onboarding",
	"pi.providers": "/providers",
	"pi.sessions": "/sessions",
	"pi.files": "/files",
	"pi.harness": "/harness",
	"pi.model-tools": "/model-tools",
	"pi.transcript": "/transcript",
};

const BASE_HOME_APPS: readonly HomeAppTile[] = [
	{
		id: "coding",
		title: "Coding",
		description: "Projects, sessions, and split panes",
		href: "/coding",
		pluginId: "pi.coding",
		enabled: true,
		available: true,
	},
	{
		id: "sessions",
		title: "Sessions",
		description: "Live conversations and history",
		href: "/sessions",
		pluginId: "pi.sessions",
		enabled: true,
		available: true,
	},
	{
		id: "providers",
		title: "Providers",
		description: "Model accounts and selection",
		href: "/providers",
		pluginId: "pi.providers",
		enabled: true,
		available: true,
	},
	{
		id: "settings",
		title: "Global Settings",
		description: "Workspace settings and sharing",
		href: "/settings",
		pluginId: "pi.things",
		enabled: true,
		available: true,
	},
];

function makeBaseState(nowMs: number, overrides: Partial<FirstRunState>): FirstRunState {
	return {
		role: "owner",
		step: "welcome",
		resumeStep: "welcome",
		selectedProviderId: null,
		selectedModelId: null,
		providerStatus: "online",
		providerError: null,
		popupDenied: false,
		projectId: null,
		projectName: null,
		sessionId: null,
		firstMessageSent: false,
		replyReceived: false,
		zeroProviderHandled: true,
		projectCreateCount: 0,
		sessionCreateCount: 0,
		staleNotice: null,
		lastUpdatedMs: nowMs,
		...overrides,
	};
}

export function isOwnerTourStep(step: OnboardingStep): step is ActiveTourStep {
	return OWNER_TOUR_STEPS.has(step);
}

export function normalizeUserRole(rawRole: string | null | undefined): UserProfileRole {
	return rawRole?.trim().toLowerCase() === "owner" ? "owner" : "invitee";
}

function clampResumeStep(
	candidate: ActiveTourStep,
	hasProvider: boolean,
	hasProject: boolean,
): ActiveTourStep {
	if (candidate === "first_session") {
		if (!hasProvider) return "choose_provider";
		if (!hasProject) return "create_project";
		return "first_session";
	}
	if (candidate === "create_project" && !hasProvider) {
		return "choose_provider";
	}
	return candidate;
}

export function createInitialFirstRunState(facts: ServerFacts, nowMs = Date.now()): FirstRunState {
	const existingProvider = facts.providerIds[0] ?? null;
	const existingProject = facts.projectIds[0] ?? null;
	const existingSession = facts.sessionIds[0] ?? null;

	if (facts.role === "invitee") {
		return makeBaseState(nowMs, {
			role: "invitee",
			step: "skipped",
			selectedProviderId: existingProvider,
			projectId: existingProject,
			sessionId: existingSession,
		});
	}

	if (existingProject !== null) {
		return makeBaseState(nowMs, {
			step: "complete",
			resumeStep: "first_session",
			selectedProviderId: existingProvider,
			projectId: existingProject,
			sessionId: existingSession,
			firstMessageSent: existingSession !== null,
			replyReceived: existingSession !== null,
			projectCreateCount: 1,
			sessionCreateCount: existingSession !== null ? 1 : 0,
		});
	}

	const initialStep: ActiveTourStep = existingProvider ? "create_project" : "welcome";
	return makeBaseState(nowMs, {
		step: initialStep,
		resumeStep: initialStep,
		selectedProviderId: existingProvider,
		sessionId: existingSession,
	});
}

function findMissingNotice(id: string | null, validIds: readonly string[], label: string): string {
	return id !== null && !validIds.includes(id) ? label : "";
}

export function pruneStaleRefs(state: FirstRunState, facts: ServerFacts): {
	readonly selectedProviderId: string | null;
	readonly projectId: string | null;
	readonly projectName: string | null;
	readonly sessionId: string | null;
	readonly staleNotice: string | null;
} {
	const reasons = [
		findMissingNotice(state.selectedProviderId, facts.providerIds, "Selected provider was removed."),
		findMissingNotice(state.projectId, facts.projectIds, "Tour project was removed."),
		findMissingNotice(state.sessionId, facts.sessionIds, "Tour session was removed."),
	].filter(Boolean);

	const hasProject = state.projectId !== null && facts.projectIds.includes(state.projectId);
	const hasSession = state.sessionId !== null && facts.sessionIds.includes(state.sessionId);
	const hasProvider = state.selectedProviderId !== null && facts.providerIds.includes(state.selectedProviderId);

	return {
		selectedProviderId: hasProvider
			? state.selectedProviderId
			: (state.step === "welcome" ? null : (facts.providerIds[0] ?? null)),
		projectId: hasProject ? state.projectId : null,
		projectName: hasProject ? state.projectName : null,
		sessionId: hasSession ? state.sessionId : null,
		staleNotice: reasons.length > 0 ? reasons.join(" ") : state.staleNotice,
	};
}

export function reconcileFirstRunState(
	state: FirstRunState,
	facts: ServerFacts,
	nowMs = Date.now(),
): FirstRunState {
	const refs = pruneStaleRefs(state, facts);
	if (facts.role === "invitee") {
		return {
			...state,
			...refs,
			role: "invitee",
			step: "skipped",
			zeroProviderHandled: true,
			staleNotice: null,
			lastUpdatedMs: nowMs,
		};
	}

	const hasProvider = refs.selectedProviderId !== null;
	const hasProject = refs.projectId !== null;
	const nextResume = clampResumeStep(state.resumeStep, hasProvider, hasProject);
	const nextStep = isOwnerTourStep(state.step) ? clampResumeStep(state.step, hasProvider, hasProject) : state.step;

	return {
		...state,
		...refs,
		role: "owner",
		step: nextStep,
		resumeStep: isOwnerTourStep(nextStep) ? nextStep : nextResume,
		zeroProviderHandled: true,
		lastUpdatedMs: nowMs,
	};
}

export function resolveLandingSurface(state: FirstRunState): LandingSurface {
	if (state.role === "invitee") return "invitee_home";
	return isOwnerTourStep(state.step) ? "owner_tour" : "owner_home";
}

type EventHandler<K extends FirstRunEvent["type"]> = (
	state: FirstRunState,
	event: Extract<FirstRunEvent, { type: K }>,
	nowMs: number,
) => FirstRunState;

const OWNER_EVENT_HANDLERS: { readonly [K in FirstRunEvent["type"]]: EventHandler<K> } = {
	SWITCH_ROLE: (state, event, nowMs) =>
		event.role === "invitee"
			? { ...state, role: "invitee", step: "skipped", zeroProviderHandled: true, lastUpdatedMs: nowMs }
			: { ...state, role: "owner", lastUpdatedMs: nowMs },
	START_TOUR: (state, _event, nowMs) => {
		const nextStep: ActiveTourStep = state.selectedProviderId ? "create_project" : "choose_provider";
		return { ...state, step: nextStep, resumeStep: nextStep, zeroProviderHandled: true, staleNotice: null, lastUpdatedMs: nowMs };
	},
	SELECT_PROVIDER: (state, event, nowMs) => {
		const nextStep: ActiveTourStep = state.projectId ? "first_session" : "create_project";
		return {
			...state,
			selectedProviderId: event.providerId,
			selectedModelId: event.modelId ?? state.selectedModelId,
			providerStatus: "online",
			providerError: null,
			popupDenied: false,
			step: nextStep,
			resumeStep: nextStep,
			zeroProviderHandled: true,
			staleNotice: null,
			lastUpdatedMs: nowMs,
		};
	},
	PROVIDER_OFFLINE: (state, event, nowMs) => ({
		...state,
		providerStatus: "offline",
		providerError: event.error,
		lastUpdatedMs: nowMs,
	}),
	RETRY_PROVIDER: (state, _event, nowMs) => ({
		...state,
		providerStatus: "online",
		providerError: null,
		lastUpdatedMs: nowMs,
	}),
	POPUP_DENIED: (state, _event, nowMs) => ({ ...state, popupDenied: true, lastUpdatedMs: nowMs }),
	CLEAR_POPUP_DENIED: (state, _event, nowMs) => ({ ...state, popupDenied: false, lastUpdatedMs: nowMs }),
	CREATE_PROJECT: (state, event, nowMs) => {
		if (!state.selectedProviderId) {
			return { ...state, step: "choose_provider", resumeStep: "choose_provider", zeroProviderHandled: true, lastUpdatedMs: nowMs };
		}
		const exists = state.projectId !== null;
		return {
			...state,
			projectId: exists ? state.projectId : event.projectId,
			projectName: exists ? state.projectName : event.projectName,
			projectCreateCount: exists ? state.projectCreateCount : state.projectCreateCount + 1,
			step: "first_session",
			resumeStep: "first_session",
			staleNotice: null,
			lastUpdatedMs: nowMs,
		};
	},
	CREATE_SESSION: (state, event, nowMs) => {
		if (!state.selectedProviderId || !state.projectId) {
			const fallback: ActiveTourStep = !state.selectedProviderId ? "choose_provider" : "create_project";
			return { ...state, step: fallback, resumeStep: fallback, lastUpdatedMs: nowMs };
		}
		const exists = state.sessionId !== null;
		return {
			...state,
			sessionId: exists ? state.sessionId : event.sessionId,
			sessionCreateCount: exists ? state.sessionCreateCount : state.sessionCreateCount + 1,
			lastUpdatedMs: nowMs,
		};
	},
	SEND_FIRST_MESSAGE: (state, _event, nowMs) =>
		state.sessionId ? { ...state, firstMessageSent: true, lastUpdatedMs: nowMs } : state,
	RECEIVE_REPLY: (state, _event, nowMs) =>
		state.sessionId
			? { ...state, firstMessageSent: true, replyReceived: true, step: "complete", lastUpdatedMs: nowMs }
			: state,
	SKIP_TOUR: (state, _event, nowMs) => ({
		...state,
		resumeStep: isOwnerTourStep(state.step) ? state.step : state.resumeStep,
		step: "skipped",
		lastUpdatedMs: nowMs,
	}),
	RESUME_TOUR: (state, _event, nowMs) => {
		const target = clampResumeStep(state.resumeStep, state.selectedProviderId !== null, state.projectId !== null);
		return { ...state, step: target, resumeStep: target, zeroProviderHandled: true, lastUpdatedMs: nowMs };
	},
	REMOVE_PROVIDER: (state, event, nowMs) => {
		if (state.selectedProviderId !== event.providerId) return state;
		const nextStep = state.step === "create_project" || state.step === "first_session" ? "choose_provider" : state.step;
		return {
			...state,
			selectedProviderId: null,
			step: nextStep,
			resumeStep: clampResumeStep(state.resumeStep, false, state.projectId !== null),
			zeroProviderHandled: true,
			staleNotice: "Selected provider was removed.",
			lastUpdatedMs: nowMs,
		};
	},
	REMOVE_PROJECT: (state, event, nowMs) => {
		if (state.projectId !== event.projectId) return state;
		const fallback: ActiveTourStep = state.selectedProviderId ? "create_project" : "choose_provider";
		return {
			...state,
			projectId: null,
			projectName: null,
			step: state.step === "first_session" ? fallback : state.step,
			resumeStep: clampResumeStep(state.resumeStep, state.selectedProviderId !== null, false),
			staleNotice: "Tour project was removed.",
			lastUpdatedMs: nowMs,
		};
	},
	REMOVE_SESSION: (state, event, nowMs) => {
		if (state.sessionId !== event.sessionId) return state;
		return {
			...state,
			sessionId: null,
			firstMessageSent: false,
			replyReceived: false,
			staleNotice: "Tour session was removed.",
			lastUpdatedMs: nowMs,
		};
	},
};

export function applyFirstRunEvent(
	state: FirstRunState,
	event: FirstRunEvent,
	nowMs = Date.now(),
): FirstRunState {
	if (event.type !== "SWITCH_ROLE" && state.role === "invitee") {
		return { ...state, step: "skipped", zeroProviderHandled: true, lastUpdatedMs: nowMs };
	}
	const handler = OWNER_EVENT_HANDLERS[event.type] as EventHandler<typeof event.type>;
	return handler(state, event, nowMs);
}

export function checkFirstRunInvariants(state: FirstRunState, facts: ServerFacts): readonly string[] {
	const violations: string[] = [];
	const pushIf = (cond: boolean, msg: string): void => {
		if (cond) violations.push(msg);
	};

	pushIf(state.step === "first_session" && state.projectId === null, "InvStepMonotonicOrResumable: first_session without projectId");
	pushIf(state.role === "invitee" && isOwnerTourStep(state.step), "InvInviteeSkipsOwnerTour: invitee entered owner tour");
	pushIf(
		state.role === "owner" &&
			facts.providerIds.length === 0 &&
			(!state.zeroProviderHandled || state.step === "create_project" || state.step === "first_session"),
		"InvZeroProviderHandled: zero-provider state not handled",
	);
	pushIf(
		state.selectedProviderId !== null && !facts.providerIds.includes(state.selectedProviderId),
		"InvNoStaleTourAfterRemoval: stale selectedProviderId",
	);
	pushIf(
		state.projectId !== null && !facts.projectIds.includes(state.projectId),
		"InvNoStaleTourAfterRemoval: stale projectId",
	);
	pushIf(
		state.sessionId !== null && !facts.sessionIds.includes(state.sessionId),
		"InvNoStaleTourAfterRemoval: stale sessionId",
	);
	return violations;
}

export function serializeFirstRunState(state: FirstRunState): string {
	return JSON.stringify(state);
}

export function deserializeFirstRunState(raw: string | null): DeserializeResult {
	if (!raw) return { ok: false, reason: "empty" };
	let parsed: Partial<FirstRunState>;
	try {
		parsed = JSON.parse(raw) as Partial<FirstRunState>;
	} catch (err) {
		return { ok: false, reason: err instanceof Error ? err.message : "invalid_json" };
	}
	if (typeof parsed !== "object" || parsed === null) {
		return { ok: false, reason: "not_object" };
	}
	if (parsed.role !== "owner" && parsed.role !== "invitee") {
		return { ok: false, reason: "invalid_role" };
	}
	if (typeof parsed.step !== "string" || !ALL_STEPS.has(parsed.step)) {
		return { ok: false, reason: "invalid_step" };
	}
	const resumeCandidate = parsed.resumeStep;
	const resumeStep: ActiveTourStep =
		typeof resumeCandidate === "string" && OWNER_TOUR_STEPS.has(resumeCandidate as OnboardingStep)
			? (resumeCandidate as ActiveTourStep)
			: "welcome";

	const state = makeBaseState(typeof parsed.lastUpdatedMs === "number" ? parsed.lastUpdatedMs : 0, {
		...parsed,
		role: parsed.role,
		step: parsed.step as OnboardingStep,
		resumeStep,
		providerStatus: parsed.providerStatus === "offline" ? "offline" : "online",
		zeroProviderHandled: parsed.zeroProviderHandled !== false,
	});
	return { ok: true, state };
}

export function readPersistedFirstRunState(): FirstRunState | null {
	const storage = globalThis.localStorage;
	if (!storage) return null;
	const decoded = deserializeFirstRunState(storage.getItem(STORAGE_KEY));
	return decoded.ok ? decoded.state : null;
}

export function writePersistedFirstRunState(state: FirstRunState): void {
	const storage = globalThis.localStorage;
	if (!storage) return;
	storage.setItem(STORAGE_KEY, serializeFirstRunState(state));
}

export function buildHomeTiles(
	offers: readonly PluginOffer[],
	objects: readonly ObjectSummary[],
	targetAppCount = 0,
): { readonly appTiles: readonly HomeAppTile[]; readonly projectTiles: readonly HomeProjectTile[] } {
	const appTiles: HomeAppTile[] = [...BASE_HOME_APPS];
	const seen = new Set(appTiles.map((a) => a.pluginId));

	for (const offer of offers) {
		if (!offer.enabled || !offer.available || seen.has(offer.id)) continue;
		seen.add(offer.id);
		appTiles.push({
			id: offer.id.replace(/[^a-z0-9-]/gi, "-"),
			title: offer.title,
			description: offer.description,
			href: BASE_APP_ROUTES[offer.id] ?? `/facet/${encodeURIComponent(offer.id)}`,
			pluginId: offer.id,
			enabled: offer.enabled,
			available: offer.available,
		});
	}

	const cappedTarget = Math.max(0, Math.min(200, Math.floor(targetAppCount)));
	for (let idx = appTiles.length; idx < cappedTarget; idx += 1) {
		const num = idx + 1;
		const pluginId = `pi.app-${num}`;
		appTiles.push({
			id: `app-${num}`,
			title: `Installed App ${num}`,
			description: `Authorized workspace app #${num}`,
			href: `/facet/${pluginId}`,
			pluginId,
			enabled: true,
			available: true,
		});
	}

	const projectTiles: HomeProjectTile[] = objects
		.filter((obj) => !obj.archived && (obj.kind === "project" || obj.kind === "pi.coding.project"))
		.map((obj) => ({
			id: obj.id,
			name: obj.name,
			kind: obj.kind,
			href: `/coding/${encodeURIComponent(obj.id)}`,
			archived: obj.archived,
		}));

	return { appTiles, projectTiles };
}
