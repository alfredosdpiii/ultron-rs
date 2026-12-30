import type { MessageParams } from "../v1/web.ts";

export type PinnedLocale = "en" | "de" | "es" | "fr" | "ja" | "ko" | "zh-Hans" | "zh-Hant";

export type LocaleTag = string;

export type TextDirection = "ltr" | "rtl";

export type LocaleMetadata = {
	readonly tag: LocaleTag;
	readonly name: string;
	readonly nativeName: string;
	readonly dir: TextDirection;
	readonly pinned: boolean;
	readonly isPseudo?: boolean;
};

export type PluralCategory = "zero" | "one" | "two" | "few" | "many" | "other";

export type PluralForms = Partial<Record<PluralCategory, string>> & {
	readonly other: string;
};

export type PluginTextEntry = {
	readonly pluginId: string;
	readonly title: string;
	readonly description: string;
};

export type LocaleCatalogBundle = {
	readonly locale: LocaleTag;
	readonly messages: Readonly<Record<string, string>>;
	readonly pluginTexts?: Readonly<Record<string, PluginTextEntry>>;
};

export type CatalogMissingEvent = {
	readonly kind: "missing-key" | "missing-placeholder" | "locale-fallback";
	readonly key: string;
	readonly requestedLocale: string;
	readonly resolvedLocale: string;
	readonly placeholder?: string;
};

export type ResolveOptions = {
	readonly locale?: LocaleTag;
	readonly params?: MessageParams;
	readonly defaultText?: string;
	readonly onDiagnostic?: (event: CatalogMissingEvent) => void;
};

export type ResolveResult = {
	readonly text: string;
	readonly requestedLocale: LocaleTag;
	readonly resolvedLocale: LocaleTag;
	readonly fallbackUsed: boolean;
	readonly missingKey: boolean;
};

export type CatalogParityIssue = {
	readonly locale: LocaleTag;
	readonly key: string;
	readonly kind: "missing-key" | "extra-key" | "placeholder-mismatch";
	readonly expectedPlaceholders?: readonly string[];
	readonly actualPlaceholders?: readonly string[];
};

export type CatalogParityReport = {
	readonly ok: boolean;
	readonly baseLocale: LocaleTag;
	readonly checkedLocales: readonly LocaleTag[];
	readonly keyCount: number;
	readonly issues: readonly CatalogParityIssue[];
};

export type LocaleSnapshot = {
	readonly locale: LocaleTag;
	readonly dir: TextDirection;
	readonly generation: number;
	readonly pendingLocale: LocaleTag | null;
	readonly loadedLocales: readonly LocaleTag[];
};

export type FacetLocaleUpdate = {
	readonly facetId: string;
	readonly locale: LocaleTag;
	readonly dir: TextDirection;
	readonly generation: number;
};

export type FacetLocaleListener = (update: FacetLocaleUpdate) => void;

export type FacetLocaleHandle = {
	readonly facetId: string;
	readonly getLocale: () => LocaleTag;
	readonly markLoaded: () => void;
	readonly dispose: () => void;
};

export type LocalePersistenceAdapter = {
	readonly read: () => string | null;
	readonly write: (locale: string | null) => void;
};

export type LocaleBundleLoader = (locale: LocaleTag) => Promise<LocaleCatalogBundle | null>;
