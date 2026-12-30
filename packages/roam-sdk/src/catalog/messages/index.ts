import type { LocaleCatalogBundle, PinnedLocale } from "../types.ts";
import { DE_BUNDLE } from "./de.ts";
import { EN_BUNDLE } from "./en.ts";
import { ES_BUNDLE } from "./es.ts";
import { FR_BUNDLE } from "./fr.ts";
import { JA_BUNDLE } from "./ja.ts";
import { KO_BUNDLE } from "./ko.ts";
import { ZH_HANS_BUNDLE } from "./zh-Hans.ts";
import { ZH_HANT_BUNDLE } from "./zh-Hant.ts";

export const PINNED_CATALOG_BUNDLES: Readonly<Record<PinnedLocale, LocaleCatalogBundle>> = {
	en: EN_BUNDLE,
	de: DE_BUNDLE,
	es: ES_BUNDLE,
	fr: FR_BUNDLE,
	ja: JA_BUNDLE,
	ko: KO_BUNDLE,
	"zh-Hans": ZH_HANS_BUNDLE,
	"zh-Hant": ZH_HANT_BUNDLE,
};

export const BUILTIN_CATALOG_LIST: readonly LocaleCatalogBundle[] = [
	EN_BUNDLE,
	DE_BUNDLE,
	ES_BUNDLE,
	FR_BUNDLE,
	JA_BUNDLE,
	KO_BUNDLE,
	ZH_HANS_BUNDLE,
	ZH_HANT_BUNDLE,
];
