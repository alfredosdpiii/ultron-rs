import type { PageRouteApi, RouteScope, RouteScopeKind, RouteTarget } from "@ultron/roam/v1/web";

type NavigationNavigateEventLike = {
	readonly canIntercept?: boolean;
	readonly hashChange?: boolean;
	readonly downloadRequest?: string | null;
	readonly formData?: FormData | null;
	readonly destination: { readonly url: string };
	readonly intercept?: (options: { readonly handler: () => void | Promise<void> }) => void;
};

type NavigationLike = {
	readonly navigate: (url: string, options?: { readonly history?: "push" | "replace" }) => { readonly finished?: Promise<unknown> };
	readonly back: () => { readonly finished?: Promise<unknown> };
	readonly forward: () => { readonly finished?: Promise<unknown> };
	readonly addEventListener: (type: "navigate", listener: (event: NavigationNavigateEventLike) => void) => void;
	readonly removeEventListener: (type: "navigate", listener: (event: NavigationNavigateEventLike) => void) => void;
};

export type RouterEnvironment = {
	readonly origin: string;
	readonly getPath: () => string;
	readonly getSearch: () => string;
	readonly navigation?: NavigationLike;
	readonly history?: {
		readonly pushState: (data: unknown, unused: string, url?: string | URL | null) => void;
		readonly replaceState: (data: unknown, unused: string, url?: string | URL | null) => void;
		readonly back: () => void;
		readonly forward: () => void;
	};
	readonly addPopState?: (listener: () => void) => () => void;
};

const STATIC_SCOPES: Readonly<Record<string, RouteScopeKind>> = {
	"/": "root",
	"/home": "home",
	"/onboarding": "home",
	"/arrival": "arrival",
	"/files": "home",
	"/composer": "home",
	"/harness": "home",
	"/providers": "home",
	"/model-tools": "home",
	"/sessions": "home",
	"/terminals": "home",
	"/transcript": "home",
	"/subagents": "home",
	"/canvas": "home",
	"/markdown": "home",
	"/host-bridge": "home",
	"/changes": "home",
	"/diff": "home",
	"/widgets": "home",
};

const WORKSPACE_PATTERNS = [/^\/fixture\/([a-z0-9-]+)$/, /^\/w\/([a-z0-9-]+)(?:\/.*)?$/] as const;
const WORKSPACE_SCOPE_KIND: RouteScopeKind = "workspace";
const ROOT_SCOPE_KIND: RouteScopeKind = "root";
const KNOWN_FIXTURE_IDS = new Set(["alpha", "beta"]);
const NON_SPA_PREFIXES = ["/_ultron-roam/", "/_chord/", "/assets/"] as const;

export function canonicalizeRoamPath(raw: string): string {
	const stripped = (raw || "/").split("?")[0]?.split("#")[0] ?? "/";
	const prefixed = stripped.startsWith("/") ? stripped : `/${stripped}`;
	return prefixed.length > 1 && prefixed.endsWith("/") ? prefixed.slice(0, -1) : prefixed;
}

function extractWorkspaceId(path: string): string | undefined {
	for (const pattern of WORKSPACE_PATTERNS) {
		const match = pattern.exec(path);
		if (match?.[1]) return match[1];
	}
	return undefined;
}

function extractModalQuery(search: string): string | undefined {
	const raw = search.startsWith("?") ? search.slice(1) : search;
	return new URLSearchParams(raw).get("modal") ?? undefined;
}

export function parseRouteScope(rawPath: string, generation: number, search = ""): RouteScope {
	const path = canonicalizeRoamPath(rawPath);
	const modalQuery = extractModalQuery(search);
	const base = modalQuery ? { path, modalQuery, generation } : { path, generation };
	const staticKind = STATIC_SCOPES[path];
	if (staticKind) return { kind: staticKind, ...base };
	const workspaceId = extractWorkspaceId(path);
	if (workspaceId) return { kind: WORKSPACE_SCOPE_KIND, workspaceId, ...base };
	return { kind: ROOT_SCOPE_KIND, ...base };
}

export function isKnownRoute(scope: RouteScope): boolean {
	if (Object.prototype.hasOwnProperty.call(STATIC_SCOPES, scope.path)) return true;
	if (
		scope.path === "/settings" ||
		scope.path === "/plugins" ||
		scope.path === "/me" ||
		scope.path === "/share" ||
		scope.path.startsWith("/share/") ||
		scope.path.startsWith("/object/") ||
		scope.path.startsWith("/facet/") ||
		scope.path === "/coding" ||
		scope.path.startsWith("/coding/") ||
		scope.path === "/terminals"
	) {
		return true;
	}
	return scope.workspaceId !== undefined && KNOWN_FIXTURE_IDS.has(scope.workspaceId);
}

export function formatRouteTargetUrl(target: string | RouteTarget): string {
	if (typeof target === "string") return target;
	const base = canonicalizeRoamPath(target.path);
	return target.modalQuery ? `${base}?modal=${encodeURIComponent(target.modalQuery)}` : base;
}

function scopesEqual(a: RouteScope, b: RouteScope): boolean {
	return (
		a.path === b.path &&
		a.kind === b.kind &&
		a.workspaceId === b.workspaceId &&
		a.modalQuery === b.modalQuery &&
		a.generation === b.generation
	);
}

function pushHistoryUrl(env: RouterEnvironment, relativeUrl: string, replace: boolean): void {
	if (!env.history) return;
	if (replace) env.history.replaceState(null, "", relativeUrl);
	else env.history.pushState(null, "", relativeUrl);
}

function commitBrowserUrl(env: RouterEnvironment, relativeUrl: string, replace: boolean): void {
	if (!env.navigation) {
		pushHistoryUrl(env, relativeUrl, replace);
		return;
	}
	try {
		env.navigation.navigate(relativeUrl, { history: replace ? "replace" : "push" });
	} catch (err) {
		void err;
		pushHistoryUrl(env, relativeUrl, replace);
	}
}

function isInterceptableSpaUrl(dest: URL, origin: string): boolean {
	if (dest.origin !== origin) return false;
	return !NON_SPA_PREFIXES.some((prefix) => dest.pathname.startsWith(prefix));
}

export function browserRouterEnv(): RouterEnvironment {
	const nav = (globalThis as { navigation?: NavigationLike }).navigation;
	return {
		origin: globalThis.location?.origin ?? "http://127.0.0.1",
		getPath: () => globalThis.location?.pathname ?? "/",
		getSearch: () => globalThis.location?.search ?? "",
		navigation: nav?.navigate ? nav : undefined,
		history: globalThis.history,
		addPopState: (listener) => {
			if (!globalThis.addEventListener) return () => {};
			globalThis.addEventListener("popstate", listener);
			return () => globalThis.removeEventListener("popstate", listener);
		},
	};
}

export type PageRouterController = PageRouteApi & {
	readonly setGeneration: (generation: number) => void;
	readonly dispose: () => void;
};

export function createPageRouter(
	initialGeneration = 1,
	env: RouterEnvironment = browserRouterEnv(),
): PageRouterController {
	let generation = initialGeneration;
	let currentScope = parseRouteScope(env.getPath(), generation, env.getSearch());
	const listeners = new Set<(scope: RouteScope) => void>();

	const emit = (next: RouteScope): void => {
		currentScope = next;
		for (const listener of listeners) listener(currentScope);
	};

	const syncFromLocation = (): void => {
		const next = parseRouteScope(env.getPath(), generation, env.getSearch());
		if (!scopesEqual(next, currentScope)) emit(next);
	};

	const onNavigate = (event: NavigationNavigateEventLike): void => {
		if (event.canIntercept === false || event.hashChange || event.downloadRequest || event.formData) return;
		const dest = new URL(event.destination.url, env.origin);
		if (!isInterceptableSpaUrl(dest, env.origin) || !event.intercept) return;
		event.intercept({
			handler: () => emit(parseRouteScope(dest.pathname, generation, dest.search)),
		});
	};

	env.navigation?.addEventListener("navigate", onNavigate);
	const removePopState = env.addPopState ? env.addPopState(syncFromLocation) : () => {};

	const navigate = (target: string | RouteTarget): void => {
		const parsedUrl = new URL(formatRouteTargetUrl(target), env.origin);
		const replace = typeof target === "object" && target.replace === true;
		commitBrowserUrl(env, parsedUrl.pathname + parsedUrl.search, replace);
		emit(parseRouteScope(parsedUrl.pathname, generation, parsedUrl.search));
	};

	return {
		current: () => currentScope,
		navigate,
		back: () => (env.navigation ? env.navigation.back() : env.history?.back()),
		forward: () => (env.navigation ? env.navigation.forward() : env.history?.forward()),
		subscribe: (listener) => {
			listeners.add(listener);
			return () => {
				listeners.delete(listener);
			};
		},
		isUsingNavigationApi: () => env.navigation !== undefined,
		setGeneration: (nextGen) => {
			generation = nextGen;
			emit({ ...currentScope, generation });
		},
		dispose: () => {
			env.navigation?.removeEventListener("navigate", onNavigate);
			removePopState();
			listeners.clear();
		},
	};
}

export function followLinks(router: PageRouteApi, root: Document | HTMLElement = document): () => void {
	const onClick = (event: Event): void => {
		const mouse = event as MouseEvent;
		if (mouse.defaultPrevented || mouse.button !== 0 || mouse.metaKey || mouse.ctrlKey || mouse.shiftKey || mouse.altKey) {
			return;
		}
		const anchor = (mouse.target as HTMLElement | null)?.closest?.("a[href]") as HTMLAnchorElement | null;
		if (!anchor || anchor.target === "_blank" || anchor.hasAttribute("download")) return;
		const url = new URL(anchor.href, globalThis.location?.origin ?? "http://127.0.0.1");
		if (url.origin !== (globalThis.location?.origin ?? url.origin)) return;
		mouse.preventDefault();
		router.navigate(url.pathname + url.search);
	};
	root.addEventListener("click", onClick);
	return () => root.removeEventListener("click", onClick);
}

export function focusRouteHeading(selector = "[data-roam-route-heading]"): boolean {
	if (typeof document === "undefined") return false;
	const el = document.querySelector(selector) as HTMLElement | null;
	if (!el) return false;
	if (!el.hasAttribute("tabindex")) el.setAttribute("tabindex", "-1");
	el.focus({ preventScroll: true });
	return document.activeElement === el;
}

export type { RouteScope, RouteScopeKind, RouteTarget };
