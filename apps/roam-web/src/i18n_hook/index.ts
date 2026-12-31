import {
	createContext,
	createElement,
	type ReactNode,
	useContext,
	useSyncExternalStore,
} from "react";
import {
	defineMessages,
	type MessageCatalog,
	type MessageMissingEvent,
	type MessageParams,
	type MessageTranslator,
} from "@ultron/roam/v1/web";
import type { LocaleSnapshot } from "../../../../packages/roam-sdk/src/catalog/index.ts";
import { createI18nRuntime, type I18nRuntime } from "../i18n/index.ts";

export const SHELL_MESSAGES = defineMessages("pi.shell", {
	en: {
		"pi.shell.brand": "Ultron Roam",
		"pi.shell.nav.label": "Primary navigation",
		"pi.shell.nav.home": "Home",
		"pi.shell.nav.files": "Files",
		"pi.shell.nav.composer": "Composer",
		"pi.shell.nav.alpha": "Fixture Alpha",
		"pi.shell.nav.beta": "Fixture Beta",
		"pi.shell.nav.fault": "Trigger Fault",
		"pi.shell.nav.unknown": "Unknown Route",
		"pi.shell.status.connecting": "Connecting",
		"pi.shell.status.connected": "Connected",
		"pi.shell.status.reconnecting": "Reconnecting",
		"pi.shell.status.disconnected": "Offline",
		"pi.shell.status.outdated": "Update available",
		"pi.shell.status.signedOut": "Signed out",
		"pi.shell.metrics.subs": "Active subscriptions: {count}",
		"pi.shell.metrics.gen": "Generation {generation}",
		"pi.shell.metrics.engine": "Router: {mode}",
		"pi.shell.action.reload": "Reload shell",
		"pi.shell.action.disconnect": "Simulate disconnect",
		"pi.shell.action.reconnect": "Reconnect",
		"pi.shell.action.back": "Back",
		"pi.shell.action.forward": "Forward",
		"pi.shell.action.resetFault": "Clear fault",
		"pi.shell.banner.outdated": "A newer shell generation ({generation}) is active. Reload to switch.",
		"pi.shell.banner.offline": "Working offline using the cached PWA shell.",
		"pi.shell.banner.swUpdate": "A new service worker version is ready.",
		"pi.shell.home.title": "Roam Web Shell",
		"pi.shell.home.summary": "Versioned browser facets, Chord v6 link, PWA cache, and keyed i18n hooks.",
		"pi.shell.fixture.alpha.title": "Fixture Alpha Workspace",
		"pi.shell.fixture.alpha.body": "Mounted via singleton React peer and live Chord v6 hold ({topic}).",
		"pi.shell.fixture.beta.title": "Fixture Beta Workspace",
		"pi.shell.fixture.beta.body": "Second deep-linked workspace facet with independent lifecycle ({topic}).",
		"pi.shell.fixture.fault.title": "Isolated Facet Error",
		"pi.shell.fixture.fault.body": "Facet {plugin} failed and was isolated. Subscriptions were disposed.",
		"pi.shell.unknown.title": "View not found",
		"pi.shell.unknown.body": "No facet matches path {path}. Return to a known workspace.",
		"pi.page.signedOut": "Signed out",
		"pi.page.signInHere": "Open a sign-in link to use Pi here.",
		"pi.page.ownerLink": "Run ultron-roam login on the host to create a sign-in link.",
		"pi.page.tooOld": "This tab is running an outdated shell generation",
		"pi.page.updateBrowser": "Reload this page to load the current bundle.",
		"pi.page.noRoot": "No root facet is mounted",
		"pi.page.noRootRepair": "Check server status and reload once a root facet is available.",
	},
});

export type TranslatorOptions = {
	readonly locale?: string;
	readonly onDiagnostic?: (event: MessageMissingEvent) => void;
};

const PLACEHOLDER_RE = /\{([a-zA-Z0-9_]+)\}/g;

export function createTranslator(
	catalog: MessageCatalog = SHELL_MESSAGES,
	options: TranslatorOptions = {},
): MessageTranslator {
	const requested = options.locale ?? catalog.defaultLocale;
	const onDiagnostic = options.onDiagnostic;
	const primary = catalog.locales[requested];
	const fallback = catalog.locales[catalog.defaultLocale] ?? {};

	return (key: string, params?: MessageParams): string => {
		const template = primary?.[key] ?? fallback[key];
		if (template === undefined) {
			onDiagnostic?.({ kind: "missing-key", key, locale: requested });
			return key;
		}
		return template.replace(PLACEHOLDER_RE, (_match, name: string) => {
			if (!params || !Object.prototype.hasOwnProperty.call(params, name)) {
				onDiagnostic?.({ kind: "missing-placeholder", key, locale: requested, placeholder: name });
				return `{${name}}`;
			}
			return String(params[name]);
		});
	};
}

const DEFAULT_RUNTIME = createI18nRuntime({ syncDocument: false });

type I18nContextValue = {
	readonly runtime: I18nRuntime;
	readonly translator: MessageTranslator;
	readonly snapshot: LocaleSnapshot;
};

const I18nContext = createContext<I18nContextValue>({
	runtime: DEFAULT_RUNTIME,
	translator: DEFAULT_RUNTIME.t,
	snapshot: DEFAULT_RUNTIME.getSnapshot(),
});

export function I18nProvider({
	runtime,
	translator,
	children,
}: {
	readonly runtime?: I18nRuntime;
	readonly translator?: MessageTranslator;
	readonly children: ReactNode;
}): ReactNode {
	const activeRuntime = runtime ?? DEFAULT_RUNTIME;
	const snapshot = useSyncExternalStore(
		activeRuntime.subscribe,
		activeRuntime.getSnapshot,
		activeRuntime.getSnapshot,
	);
	const effectiveTranslator: MessageTranslator =
		translator ?? ((key: string, params?: MessageParams) => activeRuntime.t(key, params));

	return createElement(
		I18nContext.Provider,
		{
			value: {
				runtime: activeRuntime,
				translator: effectiveTranslator,
				snapshot,
			},
		},
		children,
	);
}

export function useI18n(): MessageTranslator {
	return useContext(I18nContext).translator;
}

export function useI18nRuntime(): I18nRuntime {
	return useContext(I18nContext).runtime;
}

export function useLocaleSnapshot(): LocaleSnapshot {
	return useContext(I18nContext).snapshot;
}
