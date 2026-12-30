import type { LocaleMetadata, LocaleTag, PinnedLocale, TextDirection } from "./types.ts";

export const DEFAULT_LOCALE: PinnedLocale = "en";
export const PSEUDO_LOCALE = "pseudo" as const;

export const PINNED_LOCALES: readonly PinnedLocale[] = [
	"en",
	"de",
	"es",
	"fr",
	"ja",
	"ko",
	"zh-Hans",
	"zh-Hant",
];

const RTL_BASE_LOCALES: ReadonlySet<string> = new Set(["ar", "he", "fa", "ur", "ps", "sd", "yi"]);

export const PINNED_LOCALE_METADATA: readonly LocaleMetadata[] = [
	{ tag: "en", name: "English", nativeName: "English", dir: "ltr", pinned: true },
	{ tag: "de", name: "German", nativeName: "Deutsch", dir: "ltr", pinned: true },
	{ tag: "es", name: "Spanish", nativeName: "Español", dir: "ltr", pinned: true },
	{ tag: "fr", name: "French", nativeName: "Français", dir: "ltr", pinned: true },
	{ tag: "ja", name: "Japanese", nativeName: "日本語", dir: "ltr", pinned: true },
	{ tag: "ko", name: "Korean", nativeName: "한국어", dir: "ltr", pinned: true },
	{ tag: "zh-Hans", name: "Simplified Chinese", nativeName: "简体中文", dir: "ltr", pinned: true },
	{ tag: "zh-Hant", name: "Traditional Chinese", nativeName: "繁體中文", dir: "ltr", pinned: true },
];

export const PSEUDO_LOCALE_METADATA: LocaleMetadata = {
	tag: PSEUDO_LOCALE,
	name: "Pseudo-localization",
	nativeName: "[Ƥşḗŭḓǿ]",
	dir: "ltr",
	pinned: false,
	isPseudo: true,
};

export const ALL_SUPPORTED_LOCALE_METADATA: readonly LocaleMetadata[] = [
	...PINNED_LOCALE_METADATA,
	PSEUDO_LOCALE_METADATA,
];

const LEGACY_ALIASES: Readonly<Record<string, string>> = {
	"zh-cn": "zh-Hans",
	"zh-sg": "zh-Hans",
	"zh-tw": "zh-Hant",
	"zh-hk": "zh-Hant",
	"zh-mo": "zh-Hant",
};

export function normalizeLocaleTag(raw: string | null | undefined): LocaleTag {
	if (!raw) return DEFAULT_LOCALE;
	const trimmed = raw.trim().replaceAll("_", "-");
	if (!trimmed) return DEFAULT_LOCALE;
	const lower = trimmed.toLowerCase();
	if (lower === PSEUDO_LOCALE) return PSEUDO_LOCALE;
	const alias = LEGACY_ALIASES[lower];
	if (alias) return alias;

	const parts = trimmed.split("-").filter((p) => p.length > 0);
	if (parts.length === 0) return DEFAULT_LOCALE;

	const normalized = parts.map((part, idx) => {
		if (idx === 0) return part.toLowerCase();
		if (part.length === 4) {
			return part[0].toUpperCase() + part.slice(1).toLowerCase();
		}
		if (part.length === 2 || (part.length === 3 && /^\d+$/.test(part))) {
			return part.toUpperCase();
		}
		return part.toLowerCase();
	});
	return normalized.join("-");
}

export function resolveDirection(locale: string): TextDirection {
	const normalized = normalizeLocaleTag(locale);
	if (normalized === PSEUDO_LOCALE) return "ltr";
	const base = normalized.split("-")[0]?.toLowerCase() ?? DEFAULT_LOCALE;
	return RTL_BASE_LOCALES.has(base) ? "rtl" : "ltr";
}

export function getLocaleMetadata(locale: string): LocaleMetadata {
	const normalized = normalizeLocaleTag(locale);
	const exact = ALL_SUPPORTED_LOCALE_METADATA.find((item) => item.tag === normalized);
	if (exact) return exact;
	const base = normalized.split("-")[0] ?? DEFAULT_LOCALE;
	const parent = ALL_SUPPORTED_LOCALE_METADATA.find((item) => item.tag === base);
	if (parent) {
		return {
			...parent,
			tag: normalized,
			dir: resolveDirection(normalized),
			pinned: false,
		};
	}
	return {
		tag: normalized,
		name: normalized,
		nativeName: normalized,
		dir: resolveDirection(normalized),
		pinned: false,
	};
}

export function buildFallbackChain(
	requestedLocale: string,
	defaultLocale: LocaleTag = DEFAULT_LOCALE,
): readonly LocaleTag[] {
	const normalized = normalizeLocaleTag(requestedLocale);
	const fallback = normalizeLocaleTag(defaultLocale);
	const chain: LocaleTag[] = [];
	const push = (tag: LocaleTag): void => {
		if (tag && !chain.includes(tag)) chain.push(tag);
	};

	push(normalized);
	if (normalized !== PSEUDO_LOCALE) {
		const parts = normalized.split("-");
		for (let i = parts.length - 1; i >= 1; i--) {
			push(parts.slice(0, i).join("-"));
		}
	}
	push(fallback);
	if (fallback !== DEFAULT_LOCALE) push(DEFAULT_LOCALE);
	return chain;
}
