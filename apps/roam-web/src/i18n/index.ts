import {
	ALL_SUPPORTED_LOCALE_METADATA,
	CatalogStore,
	DEFAULT_LOCALE,
	PINNED_LOCALE_METADATA,
	type CatalogMissingEvent,
	type FacetLocaleHandle,
	type FacetLocaleListener,
	type LocaleBundleLoader,
	type LocaleCatalogBundle,
	type LocaleMetadata,
	type LocalePersistenceAdapter,
	type LocaleSnapshot,
	type LocaleTag,
	type PluginTextEntry,
	type PluralForms,
	formatDate,
	formatKeyLabel,
	formatNumber,
	formatPlural,
} from "../../../../packages/roam-sdk/src/catalog/index.ts";
import type { MessageParams, MessageTranslator } from "@ultron/roam/v1/web";

export const LOCALE_STORAGE_KEY = "roam.locale.choice";

export function createBrowserLocalePersistence(
	storage: Pick<Storage, "getItem" | "setItem" | "removeItem"> | undefined =
		typeof window !== "undefined" ? window.localStorage : undefined,
): LocalePersistenceAdapter {
	return {
		read: () => {
			try {
				return storage?.getItem(LOCALE_STORAGE_KEY) ?? null;
			} catch {
				return null;
			}
		},
		write: (locale: string | null) => {
			try {
				if (!storage) return;
				if (locale === null) {
					storage.removeItem(LOCALE_STORAGE_KEY);
				} else {
					storage.setItem(LOCALE_STORAGE_KEY, locale);
				}
			} catch {
				// Ignore storage quota or sandbox restrictions.
			}
		},
	};
}

export function applyDocumentLocale(snapshot: LocaleSnapshot): void {
	if (typeof document === "undefined" || !document.documentElement) return;
	document.documentElement.lang = snapshot.locale;
	document.documentElement.dir = snapshot.dir;
	document.documentElement.dataset.locale = snapshot.locale;
	document.documentElement.dataset.localeGen = String(snapshot.generation);
}

export type I18nRuntimeOptions = {
	readonly initialLocale?: LocaleTag;
	readonly persistence?: LocalePersistenceAdapter;
	readonly bundles?: readonly LocaleCatalogBundle[];
	readonly onDiagnostic?: (event: CatalogMissingEvent) => void;
	readonly syncDocument?: boolean;
};

export type I18nRuntime = {
	readonly store: CatalogStore;
	readonly t: MessageTranslator;
	readonly resolve: (key: string, params?: MessageParams, defaultText?: string) => string;
	readonly getSnapshot: () => LocaleSnapshot;
	readonly setLocale: (locale: LocaleTag) => LocaleSnapshot;
	readonly switchLocaleAsync: (
		locale: LocaleTag,
		loader: LocaleBundleLoader,
	) => Promise<{ readonly applied: boolean; readonly snapshot: LocaleSnapshot }>;
	readonly subscribe: (listener: (snapshot: LocaleSnapshot) => void) => () => void;
	readonly registerFacet: (
		facetId: string,
		listener: FacetLocaleListener,
		options?: { readonly loaded?: boolean },
	) => FacetLocaleHandle;
	readonly registerHostStrings: (locale: LocaleTag, messages: Readonly<Record<string, string>>) => void;
	readonly getPluginText: (pluginId: string) => PluginTextEntry;
	readonly formatPlural: (count: number, forms: PluralForms, params?: MessageParams) => string;
	readonly formatDate: (value: Date | number | string, options?: Intl.DateTimeFormatOptions) => string;
	readonly formatNumber: (value: number, options?: Intl.NumberFormatOptions) => string;
	readonly formatKeyLabel: (chord: string) => string;
	readonly supportedLocales: readonly LocaleMetadata[];
	readonly pinnedLocales: readonly LocaleMetadata[];
};

export function createI18nRuntime(options: I18nRuntimeOptions = {}): I18nRuntime {
	const persistence = options.persistence ?? createBrowserLocalePersistence();
	const store = new CatalogStore({
		initialLocale: options.initialLocale,
		defaultLocale: DEFAULT_LOCALE,
		bundles: options.bundles,
		persistence,
		onDiagnostic: options.onDiagnostic,
	});

	let cachedSnapshot = store.getSnapshot();
	const syncDoc = options.syncDocument !== false;
	if (syncDoc) {
		applyDocumentLocale(cachedSnapshot);
	}

	store.subscribe((next) => {
		cachedSnapshot = next;
		if (syncDoc) {
			applyDocumentLocale(next);
		}
	});

	const resolve = (key: string, params?: MessageParams, defaultText?: string): string =>
		store.t(key, params, defaultText);

	return {
		store,
		t: (key: string, params?: MessageParams) => store.t(key, params),
		resolve,
		getSnapshot: () => cachedSnapshot,
		setLocale: (locale: LocaleTag) => store.setLocale(locale),
		switchLocaleAsync: (locale: LocaleTag, loader: LocaleBundleLoader) =>
			store.switchLocaleAsync(locale, loader),
		subscribe: (listener: (snapshot: LocaleSnapshot) => void) => store.subscribe(listener),
		registerFacet: (facetId, listener, opts) => store.registerFacet(facetId, listener, opts),
		registerHostStrings: (locale, messages) => store.registerHostStrings(locale, messages),
		getPluginText: (pluginId: string) => store.getPluginText(pluginId),
		formatPlural: (count, forms, params) => formatPlural(store.getLocale(), count, forms, params),
		formatDate: (value, opts) => formatDate(store.getLocale(), value, opts),
		formatNumber: (value, opts) => formatNumber(store.getLocale(), value, opts),
		formatKeyLabel: (chord) => formatKeyLabel(store.getLocale(), chord),
		supportedLocales: ALL_SUPPORTED_LOCALE_METADATA,
		pinnedLocales: PINNED_LOCALE_METADATA,
	};
}

export * from "../../../../packages/roam-sdk/src/catalog/index.ts";
