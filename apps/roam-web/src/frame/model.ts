export type ShareRole = "none" | "viewer" | "editor" | "admin";

export type ThingKindDef = {
	readonly id: string;
	readonly title: string;
	readonly description: string;
	readonly icon: string;
	readonly fields: readonly string[];
};

export type ElevationStatus = {
	readonly active: boolean;
	readonly expiresAtMs: number | null;
	readonly remainingMs: number;
};

export type MemberRecord = {
	readonly personId: string;
	readonly name: string;
	readonly role: string;
};

export type GroupRecord = {
	readonly id: string;
	readonly name: string;
	readonly memberIds: readonly string[];
	readonly createdAtMs: number;
};

export type ObjectSummary = {
	readonly id: string;
	readonly name: string;
	readonly kind: string;
	readonly parentId: string | null;
	readonly orderIndex: number;
	readonly ownerId: string;
	readonly isPrivate: boolean;
	readonly archived: boolean;
	readonly effectiveRole: ShareRole;
	readonly visibleActions: readonly string[];
};

export type EffectiveSetting = {
	readonly key: string;
	readonly value: string;
	readonly sourceObjectId: string;
	readonly inherited: boolean;
	readonly overridden: boolean;
	readonly disabled: boolean;
	readonly locked: boolean;
};

export type ObjectDetail = {
	readonly object: ObjectSummary;
	readonly privateNote: string;
	readonly effectiveSettings: readonly EffectiveSetting[];
	readonly accessVersion: number;
	readonly revision: number;
};

export type PluginOffer = {
	readonly id: string;
	readonly title: string;
	readonly description: string;
	readonly optIn: boolean;
	readonly enabled: boolean;
	readonly available: boolean;
	readonly activationUnit: string | null;
};

export type ThingsSnapshot = {
	readonly me: MemberRecord;
	readonly elevation: ElevationStatus;
	readonly kinds: readonly ThingKindDef[];
	readonly objects: readonly ObjectSummary[];
	readonly groups: readonly GroupRecord[];
	readonly members: readonly MemberRecord[];
	readonly offers: readonly PluginOffer[];
	readonly accessVersion: number;
	readonly revision: number;
};

export type AppTile = {
	readonly id: string;
	readonly label: string;
	readonly href: string;
	readonly pluginId: string;
	readonly mobileVisible: boolean;
};

export const ATOMIC_ACTIVATION_UNIT = ["pi.chrome", "pi.things"] as const;

export const APP_TILES: readonly AppTile[] = [
	{ id: "home", label: "Home", href: "/", pluginId: "pi.chrome", mobileVisible: true },
	{ id: "coding", label: "Coding", href: "/coding", pluginId: "pi.coding", mobileVisible: true },
	{ id: "harness", label: "Harness", href: "/harness", pluginId: "pi.harness", mobileVisible: true },
	{ id: "settings", label: "Settings", href: "/settings", pluginId: "pi.things", mobileVisible: true },
	{ id: "share", label: "Share", href: "/share/root-workspace", pluginId: "pi.things", mobileVisible: true },
	{ id: "plugins", label: "Plugins", href: "/plugins", pluginId: "pi.chrome", mobileVisible: true },
	{ id: "me", label: "Me", href: "/me", pluginId: "pi.chrome", mobileVisible: true },
	{ id: "files", label: "Files", href: "/files", pluginId: "pi.files", mobileVisible: false },
];

export type FacetAvailabilityResult =
	| { readonly status: "ready"; readonly offer: PluginOffer }
	| { readonly status: "opt-in-disabled"; readonly offer: PluginOffer; readonly message: string }
	| { readonly status: "unavailable"; readonly pluginId: string; readonly fallbackTitle: string; readonly fallbackBody: string };

export function resolveFacetAvailability(offers: readonly PluginOffer[], pluginId: string): FacetAvailabilityResult {
	const found = offers.find((o) => o.id === pluginId);
	if (!found || !found.available) {
		return {
			status: "unavailable",
			pluginId,
			fallbackTitle: "Facet unavailable",
			fallbackBody: `Facet ${pluginId} is not installed or unavailable in this generation. Core workspace navigation remains active.`,
		};
	}
	if (!found.enabled) {
		return {
			status: "opt-in-disabled",
			offer: found,
			message: `Enable opt-in offer "${found.title}" in Plugins to use this surface.`,
		};
	}
	return { status: "ready", offer: found };
}

export function canToggleOffer(offer: PluginOffer, nextEnabled: boolean): { readonly ok: boolean; readonly reason?: string } {
	if (!offer.available) {
		return { ok: false, reason: `Facet ${offer.id} is unavailable.` };
	}
	if (offer.activationUnit && !nextEnabled) {
		return { ok: false, reason: `Atomic activation unit ${offer.activationUnit} cannot be half-disabled.` };
	}
	return { ok: true };
}

export type FrameRouteMatch =
	| { readonly kind: "things-admin" }
	| { readonly kind: "model-providers" }
	| { readonly kind: "plugins" }
	| { readonly kind: "me" }
	| { readonly kind: "share"; readonly objectId: string }
	| { readonly kind: "object"; readonly objectId: string }
	| { readonly kind: "coding"; readonly path: string }
	| { readonly kind: "facet"; readonly pluginId: string }
	| { readonly kind: "other" };

const STATIC_FRAME_ROUTES: Readonly<Record<string, FrameRouteMatch>> = {
	"/settings": { kind: "things-admin" },
	"/providers": { kind: "model-providers" },
	"/plugins": { kind: "plugins" },
	"/me": { kind: "me" },
	"/share": { kind: "share", objectId: "root-workspace" },
};

export function matchFrameRoute(path: string): FrameRouteMatch {
	const normalized = path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
	const exact = STATIC_FRAME_ROUTES[normalized];
	if (exact) return exact;
	const shareMatch = /^\/share\/([a-zA-Z0-9._-]+)$/.exec(normalized);
	if (shareMatch && shareMatch[1]) return { kind: "share", objectId: shareMatch[1] };
	const objMatch = /^\/object\/([a-zA-Z0-9._-]+)$/.exec(normalized);
	if (objMatch && objMatch[1]) return { kind: "object", objectId: objMatch[1] };
	if (normalized === "/coding" || normalized.startsWith("/coding/")) {
		return { kind: "coding", path: normalized };
	}
	const facetMatch = /^\/facet\/([a-zA-Z0-9._-]+)$/.exec(normalized);
	if (facetMatch && facetMatch[1]) return { kind: "facet", pluginId: facetMatch[1] };
	return { kind: "other" };
}

const TOKEN_STORAGE_KEY = "roam.bearer.token";
const REDEEM_TOKEN_STORAGE_KEY = "ultron.roam.token";

type TokenGlobal = {
	__ROAM_BEARER_TOKEN__?: string;
	sessionStorage?: Storage;
	localStorage?: Storage;
};

function tokenStorageSlots(win: TokenGlobal): ReadonlyArray<readonly [Storage | undefined, string]> {
	return [
		[win.sessionStorage, TOKEN_STORAGE_KEY],
		[win.localStorage, REDEEM_TOKEN_STORAGE_KEY],
	];
}

export function readStoredBearerToken(): string | null {
	const win = globalThis as unknown as TokenGlobal;
	if (typeof win.__ROAM_BEARER_TOKEN__ === "string" && win.__ROAM_BEARER_TOKEN__.length > 0) {
		return win.__ROAM_BEARER_TOKEN__;
	}
	for (const [storage, key] of tokenStorageSlots(win)) {
		const stored = storage?.getItem(key);
		if (stored && stored.length > 0) return stored;
	}
	return null;
}

export function writeStoredBearerToken(token: string | null): void {
	const win = globalThis as unknown as TokenGlobal;
	if (!token) {
		delete win.__ROAM_BEARER_TOKEN__;
		for (const [storage, key] of tokenStorageSlots(win)) storage?.removeItem(key);
		return;
	}
	win.__ROAM_BEARER_TOKEN__ = token;
	win.sessionStorage?.setItem(TOKEN_STORAGE_KEY, token);
}

export type ApiResult<T> =
	| { readonly ok: true; readonly status: number; readonly data: T }
	| { readonly ok: false; readonly status: number; readonly error: string; readonly message: string };

async function decodeResponseJson(res: Response): Promise<Record<string, unknown> | null> {
	const text = await res.text();
	if (text.trim().length === 0) return null;
	return JSON.parse(text) as Record<string, unknown>;
}

export async function apiRequest<T>(
	method: "GET" | "POST",
	path: string,
	body?: unknown,
	tokenOverride?: string | null,
	fetchImpl: typeof fetch = globalThis.fetch,
): Promise<ApiResult<T>> {
	const token = tokenOverride ?? readStoredBearerToken();
	const headers: Record<string, string> = {};
	if (token) headers.Authorization = `Bearer ${token}`;
	if (body !== undefined) headers["Content-Type"] = "application/json";
	try {
		const res = await fetchImpl(path, {
			method,
			headers,
			cache: "no-store",
			body: body === undefined ? undefined : JSON.stringify(body),
		});
		const parsed = await decodeResponseJson(res);
		if (!res.ok) {
			const errCode = typeof parsed?.error === "string" ? parsed.error : `http_${res.status}`;
			const errMsg = typeof parsed?.message === "string" ? parsed.message : `HTTP ${res.status}`;
			return { ok: false, status: res.status, error: errCode, message: errMsg };
		}
		return { ok: true, status: res.status, data: parsed as T };
	} catch (err) {
		return {
			ok: false,
			status: 0,
			error: "network_error",
			message: err instanceof Error ? err.message : String(err),
		};
	}
}
