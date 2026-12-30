import { ERROR_MAX, type ErrorKind, type ErrorReport } from "./bridge.ts";

export {
	BRIDGE_CHANNEL,
	ERROR_MAX,
	PRESENCE_MAX,
	RUN_VALUE_MAX,
	SEND_MAX,
	STATE_OPS_MAX,
	downloadName,
	parseBridgeMessage,
	withinSend,
	type BridgeCall,
	type BridgeMessage,
	type ErrorReport,
	type FrameAnswer,
} from "./bridge.ts";
export { getExportStatus, getSubpathInventory, isExportFrozen } from "./inventory.ts";
export * from "../host/index.ts";

export const SUBPATH = "./v1/web" as const;

export const WEB_HOST_PACKAGE_IDS = [
	"@ultron/roam/v1",
	"@ultron/roam/v1/web",
	"@ultron/roam/v1/web/kit",
	"@earendil-works/pi-roam/v1",
	"@earendil-works/pi-roam/v1/web",
	"@earendil-works/pi-roam/v1/web/kit",
	"react",
	"react/jsx-runtime",
	"react-dom",
	"react-dom/client",
	"@base-ui/react/button",
	"@base-ui/react/collapsible",
	"@base-ui/react/popover",
	"@base-ui/react/tooltip",
	"marked",
] as const;

export type HostPackageId = (typeof WEB_HOST_PACKAGE_IDS)[number];

export type ConnectionState = "connecting" | "connected" | "reconnecting" | "disconnected" | "signed-out" | "outdated";

export type RouteScopeKind = "root" | "home" | "workspace" | "arrival";

export type RouteScope = {
	readonly kind: RouteScopeKind;
	readonly workspaceId?: string;
	readonly path: string;
	readonly modalQuery?: string;
	readonly generation: number;
};

export type RouteTarget = {
	readonly path: string;
	readonly scope?: RouteScopeKind;
	readonly workspaceId?: string;
	readonly modalQuery?: string;
	readonly replace?: boolean;
};

export type PageRouteApi = {
	readonly current: () => RouteScope;
	readonly navigate: (target: string | RouteTarget) => void;
	readonly back: () => void;
	readonly forward: () => void;
	readonly subscribe: (listener: (scope: RouteScope) => void) => () => void;
	readonly isUsingNavigationApi: () => boolean;
};

export type BaseBundleMeta = {
	readonly baseHash: string;
	readonly pluginBundleHash: string;
	readonly generation: number;
	readonly fixtureFingerprint?: string;
};

export type RegistryToken<T> = {
	readonly id: string;
	readonly defaultValue?: T;
	readonly _phantom?: (value: T) => void;
};

export function createRegistryToken<T>(id: string, defaultValue?: T): RegistryToken<T> {
	return defaultValue === undefined ? { id } : { id, defaultValue };
}

export type RegistryReader = {
	readonly get: <T>(token: RegistryToken<T>) => T | undefined;
	readonly list: <T>(token: RegistryToken<T>) => readonly T[];
};

export function useRegistry<T>(reader: RegistryReader, token: RegistryToken<T>): readonly T[] {
	return reader.list(token);
}

export type PageSlotDef<Props = Record<string, unknown>> = {
	readonly id: string;
	readonly plugin: string;
	readonly order?: number;
	readonly render: (props: Props) => unknown;
};

export type FacetContext = {
	readonly pluginId: string;
	readonly generation: number;
	readonly route: PageRouteApi;
	readonly t: MessageTranslator;
	readonly subscribe: (topic: string, onUpdate: (payload: unknown) => void) => () => void;
	readonly reportError: (where: string, error: unknown) => void;
};

export type FacetModule = {
	readonly id: string;
	readonly version: string;
	readonly cssHash?: string;
	readonly cssHref?: string;
	readonly mount: (ctx: FacetContext) => (() => void) | void;
	readonly render?: (ctx: FacetContext) => unknown;
};

export type PageRoot = PageSlotDef<{ readonly scope: RouteScope }>;
export type PageConnection = {
	readonly state: ConnectionState;
	readonly generation: number;
	readonly activeSubscriptions: number;
};
export type Components = Readonly<Record<string, unknown>>;
export type LinkBase = string;

export const PageRootToken: RegistryToken<PageRoot> = createRegistryToken<PageRoot>("pi.page.root");
export const PageConnectionToken: RegistryToken<PageConnection> = createRegistryToken<PageConnection>("pi.page.connection");
export const ComponentsToken: RegistryToken<Components> = createRegistryToken<Components>("pi.page.components");
export const LinkBaseToken: RegistryToken<LinkBase> = createRegistryToken<LinkBase>("pi.page.linkBase", "/");

export type MessageParams = Readonly<Record<string, string | number>>;
export type MessageBundle = Readonly<Record<string, string>>;
export type MessageCatalog<K extends string = string> = {
	readonly namespace: string;
	readonly defaultLocale: string;
	readonly locales: Readonly<Record<string, Readonly<Record<K, string>>>>;
};

export type MessageMissingEvent = {
	readonly kind: "missing-key" | "missing-placeholder";
	readonly key: string;
	readonly locale: string;
	readonly placeholder?: string;
};

export type MessageTranslator = (key: string, params?: MessageParams) => string;

export function defineMessages<const L extends Readonly<Record<string, MessageBundle>>>(
	namespace: string,
	locales: L,
	defaultLocale = "en",
): MessageCatalog<Extract<keyof L[keyof L], string>> {
	return {
		namespace,
		defaultLocale,
		locales: locales as Readonly<Record<string, Readonly<Record<Extract<keyof L[keyof L], string>, string>>>>,
	};
}

export type CodeToken = {
	readonly text: string;
	readonly kind: "plain" | "keyword" | "string" | "comment" | "number" | "punctuation";
};

export type CodeTokenizer = {
	readonly tokenize: (source: string, language: string) => Promise<readonly (readonly CodeToken[])[]>;
	readonly hasLanguage: (language: string) => boolean;
};

export type DiagramRenderResult = {
	readonly svg: string;
	readonly engine: "pele" | "fallback";
	readonly degraded: boolean;
};

export type DiagramEngine = {
	readonly render: (source: string) => Promise<DiagramRenderResult>;
};

export type MarkdownEngine = {
	readonly renderHtml: (markdown: string) => Promise<string>;
};

export type PageEngines = {
	readonly markdown: MarkdownEngine;
	readonly code: CodeTokenizer;
	readonly diagrams: DiagramEngine;
};

export function createErrorReport(
	where: string,
	error: unknown,
	kind: ErrorKind = "uncaught",
): ErrorReport {
	const name = error instanceof Error ? error.name : "Error";
	const rawMessage = error instanceof Error ? error.message : String(error);
	const stack = error instanceof Error && typeof error.stack === "string" ? `\n${error.stack}` : "";
	const text = `${where}: ${name}: ${rawMessage}${stack}`.slice(0, ERROR_MAX);
	return { kind, text };
}
