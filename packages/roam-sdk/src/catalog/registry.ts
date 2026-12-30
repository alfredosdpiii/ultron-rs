import type { MessageParams } from "../v1/web.ts";
import {
	extractPlaceholders,
	humanizeMissingKey,
	interpolateMessage,
	pseudoLocalize,
} from "./format.ts";
import {
	DEFAULT_LOCALE,
	PINNED_LOCALES,
	PSEUDO_LOCALE,
	buildFallbackChain,
	normalizeLocaleTag,
	resolveDirection,
} from "./locales.ts";
import { BUILTIN_CATALOG_LIST } from "./messages/index.ts";
import type {
	CatalogMissingEvent,
	CatalogParityIssue,
	CatalogParityReport,
	FacetLocaleHandle,
	FacetLocaleListener,
	LocaleBundleLoader,
	LocaleCatalogBundle,
	LocalePersistenceAdapter,
	LocaleSnapshot,
	LocaleTag,
	PluginTextEntry,
	ResolveOptions,
	ResolveResult,
} from "./types.ts";

export type CatalogStoreOptions = {
	readonly initialLocale?: LocaleTag;
	readonly defaultLocale?: LocaleTag;
	readonly bundles?: readonly LocaleCatalogBundle[];
	readonly persistence?: LocalePersistenceAdapter;
	readonly onDiagnostic?: (event: CatalogMissingEvent) => void;
};

type FacetRecord = {
	readonly facetId: string;
	readonly listener: FacetLocaleListener;
	loaded: boolean;
	lastDeliveredGen: number;
};

export function resolveMessageFromBundles(
	bundles: ReadonlyMap<LocaleTag, Record<string, string>>,
	hostStrings: ReadonlyMap<LocaleTag, Record<string, string>>,
	key: string,
	options: ResolveOptions = {},
	defaultLocale: LocaleTag = DEFAULT_LOCALE,
): ResolveResult {
	const requested = normalizeLocaleTag(options.locale ?? defaultLocale);
	const isPseudo = requested === PSEUDO_LOCALE;
	const chain = isPseudo ? [defaultLocale] : buildFallbackChain(requested, defaultLocale);

	let foundTemplate: string | undefined;
	let resolvedLocale: LocaleTag = defaultLocale;
	for (const candidate of chain) {
		const hostHit = hostStrings.get(candidate)?.[key];
		if (hostHit !== undefined) {
			foundTemplate = hostHit;
			resolvedLocale = candidate;
			break;
		}
		const bundleHit = bundles.get(candidate)?.[key];
		if (bundleHit !== undefined) {
			foundTemplate = bundleHit;
			resolvedLocale = candidate;
			break;
		}
	}

	if (foundTemplate === undefined) {
		options.onDiagnostic?.({
			kind: "missing-key",
			key,
			requestedLocale: requested,
			resolvedLocale: defaultLocale,
		});
		const safeText = options.defaultText ?? humanizeMissingKey(key);
		return {
			text: isPseudo ? pseudoLocalize(safeText) : safeText,
			requestedLocale: requested,
			resolvedLocale: defaultLocale,
			fallbackUsed: true,
			missingKey: true,
		};
	}

	const fallbackUsed = !isPseudo && resolvedLocale !== requested;
	if (fallbackUsed) {
		options.onDiagnostic?.({
			kind: "locale-fallback",
			key,
			requestedLocale: requested,
			resolvedLocale,
		});
	}

	const prepared = isPseudo ? pseudoLocalize(foundTemplate) : foundTemplate;
	const text = interpolateMessage(prepared, options.params, (placeholder) => {
		options.onDiagnostic?.({
			kind: "missing-placeholder",
			key,
			requestedLocale: requested,
			resolvedLocale,
			placeholder,
		});
	});

	return {
		text,
		requestedLocale: requested,
		resolvedLocale: isPseudo ? PSEUDO_LOCALE : resolvedLocale,
		fallbackUsed,
		missingKey: false,
	};
}

export class CatalogStore {
	private readonly defaultLocale: LocaleTag;
	private readonly bundles = new Map<LocaleTag, Record<string, string>>();
	private readonly hostStrings = new Map<LocaleTag, Record<string, string>>();
	private readonly pluginTexts = new Map<LocaleTag, Record<string, PluginTextEntry>>();
	private readonly listeners = new Set<(snapshot: LocaleSnapshot) => void>();
	private readonly facets = new Map<string, FacetRecord>();
	private readonly persistence?: LocalePersistenceAdapter;
	private readonly onDiagnostic?: (event: CatalogMissingEvent) => void;
	private activeLocale: LocaleTag;
	private generation = 1;
	private requestSeq = 0;
	private pendingLocale: LocaleTag | null = null;

	constructor(options: CatalogStoreOptions = {}) {
		this.defaultLocale = normalizeLocaleTag(options.defaultLocale ?? DEFAULT_LOCALE);
		this.persistence = options.persistence;
		this.onDiagnostic = options.onDiagnostic;

		const initialBundles = options.bundles ?? BUILTIN_CATALOG_LIST;
		for (const bundle of initialBundles) {
			this.registerBundle(bundle);
		}

		const persisted = this.persistence?.read() ?? null;
		this.activeLocale = normalizeLocaleTag(options.initialLocale ?? persisted ?? this.defaultLocale);
	}

	registerBundle(bundle: LocaleCatalogBundle): void {
		const tag = normalizeLocaleTag(bundle.locale);
		const existing = this.bundles.get(tag) ?? {};
		this.bundles.set(tag, { ...existing, ...bundle.messages });
		if (bundle.pluginTexts) {
			this.registerPluginTexts(tag, bundle.pluginTexts);
		}
	}

	registerHostStrings(locale: LocaleTag, messages: Readonly<Record<string, string>>): void {
		const tag = normalizeLocaleTag(locale);
		const existing = this.hostStrings.get(tag) ?? {};
		this.hostStrings.set(tag, { ...existing, ...messages });
		if (tag === this.activeLocale || tag === this.defaultLocale) {
			this.notifyAll();
		}
	}

	registerPluginTexts(locale: LocaleTag, entries: Readonly<Record<string, PluginTextEntry>>): void {
		const tag = normalizeLocaleTag(locale);
		const existing = this.pluginTexts.get(tag) ?? {};
		this.pluginTexts.set(tag, { ...existing, ...entries });
	}

	getLocale(): LocaleTag {
		return this.activeLocale;
	}

	getDirection(): "ltr" | "rtl" {
		return resolveDirection(this.activeLocale);
	}

	getGeneration(): number {
		return this.generation;
	}

	getSnapshot(): LocaleSnapshot {
		return {
			locale: this.activeLocale,
			dir: resolveDirection(this.activeLocale),
			generation: this.generation,
			pendingLocale: this.pendingLocale,
			loadedLocales: [...this.bundles.keys()].sort(),
		};
	}

	setLocale(nextLocale: LocaleTag): LocaleSnapshot {
		const normalized = normalizeLocaleTag(nextLocale);
		this.requestSeq += 1;
		this.activeLocale = normalized;
		this.pendingLocale = null;
		this.generation += 1;
		this.persistence?.write(normalized);
		this.notifyAll();
		return this.getSnapshot();
	}

	async switchLocaleAsync(
		nextLocale: LocaleTag,
		loader: LocaleBundleLoader,
	): Promise<{ readonly applied: boolean; readonly snapshot: LocaleSnapshot }> {
		const normalized = normalizeLocaleTag(nextLocale);
		const ticket = ++this.requestSeq;
		this.pendingLocale = normalized;
		const loaded = await loader(normalized);
		if (this.requestSeq !== ticket) {
			return { applied: false, snapshot: this.getSnapshot() };
		}
		if (loaded) {
			this.registerBundle(loaded);
		}
		this.activeLocale = normalized;
		this.pendingLocale = null;
		this.generation += 1;
		this.persistence?.write(normalized);
		this.notifyAll();
		return { applied: true, snapshot: this.getSnapshot() };
	}

	resolveMessage(key: string, options: ResolveOptions = {}): ResolveResult {
		return resolveMessageFromBundles(
			this.bundles,
			this.hostStrings,
			key,
			{
				locale: options.locale ?? this.activeLocale,
				params: options.params,
				defaultText: options.defaultText,
				onDiagnostic: options.onDiagnostic ?? this.onDiagnostic,
			},
			this.defaultLocale,
		);
	}

	t(key: string, params?: MessageParams, defaultText?: string): string {
		return this.resolveMessage(key, { params, defaultText }).text;
	}

	getPluginText(pluginId: string, locale?: LocaleTag): PluginTextEntry {
		const requested = normalizeLocaleTag(locale ?? this.activeLocale);
		const isPseudo = requested === PSEUDO_LOCALE;
		const chain = isPseudo ? [this.defaultLocale] : buildFallbackChain(requested, this.defaultLocale);
		for (const candidate of chain) {
			const hit = this.pluginTexts.get(candidate)?.[pluginId];
			if (hit) {
				if (!isPseudo) return hit;
				return {
					pluginId: hit.pluginId,
					title: pseudoLocalize(hit.title),
					description: pseudoLocalize(hit.description),
				};
			}
		}
		const fallbackTitle = humanizeMissingKey(pluginId);
		return {
			pluginId,
			title: isPseudo ? pseudoLocalize(fallbackTitle) : fallbackTitle,
			description: "",
		};
	}

	subscribe(listener: (snapshot: LocaleSnapshot) => void): () => void {
		this.listeners.add(listener);
		return () => {
			this.listeners.delete(listener);
		};
	}

	registerFacet(
		facetId: string,
		listener: FacetLocaleListener,
		options: { readonly loaded?: boolean } = {},
	): FacetLocaleHandle {
		const record: FacetRecord = {
			facetId,
			listener,
			loaded: options.loaded !== false,
			lastDeliveredGen: 0,
		};
		this.facets.set(facetId, record);
		if (record.loaded) {
			this.deliverFacet(record);
		}
		return {
			facetId,
			getLocale: () => this.activeLocale,
			markLoaded: () => {
				const cur = this.facets.get(facetId);
				if (!cur || cur.loaded) return;
				cur.loaded = true;
				this.deliverFacet(cur);
			},
			dispose: () => {
				this.facets.delete(facetId);
			},
		};
	}

	listBundles(): ReadonlyMap<LocaleTag, Readonly<Record<string, string>>> {
		return this.bundles;
	}

	private deliverFacet(record: FacetRecord): void {
		if (!record.loaded || record.lastDeliveredGen === this.generation) return;
		record.lastDeliveredGen = this.generation;
		record.listener({
			facetId: record.facetId,
			locale: this.activeLocale,
			dir: resolveDirection(this.activeLocale),
			generation: this.generation,
		});
	}

	private notifyAll(): void {
		const snap = this.getSnapshot();
		for (const listener of this.listeners) {
			listener(snap);
		}
		for (const facet of this.facets.values()) {
			if (facet.loaded) {
				this.deliverFacet(facet);
			}
		}
	}
}

export const LocaleRegistry = CatalogStore;
export type LocaleRegistry = CatalogStore;

export function resolveMessage(
	store: CatalogStore,
	key: string,
	options: ResolveOptions = {},
): ResolveResult {
	return store.resolveMessage(key, options);
}

export function validateCatalogParity(
	storeOrBundles: CatalogStore | readonly LocaleCatalogBundle[] = BUILTIN_CATALOG_LIST,
	baseLocale: LocaleTag = DEFAULT_LOCALE,
): CatalogParityReport {
	const bundleMap = new Map<LocaleTag, Readonly<Record<string, string>>>();
	if (storeOrBundles instanceof CatalogStore) {
		for (const [tag, msgs] of storeOrBundles.listBundles()) {
			bundleMap.set(tag, msgs);
		}
	} else {
		for (const bundle of storeOrBundles) {
			bundleMap.set(normalizeLocaleTag(bundle.locale), bundle.messages);
		}
	}

	const baseTag = normalizeLocaleTag(baseLocale);
	const baseMessages = bundleMap.get(baseTag) ?? {};
	const baseKeys = Object.keys(baseMessages).sort();
	const baseKeySet = new Set(baseKeys);
	const issues: CatalogParityIssue[] = [];
	const checkedLocales: LocaleTag[] = [];

	const targetLocales =
		storeOrBundles === BUILTIN_CATALOG_LIST ? [...PINNED_LOCALES] : [...bundleMap.keys()].sort();

	for (const locale of targetLocales) {
		checkedLocales.push(locale);
		const messages = bundleMap.get(locale);
		if (!messages) {
			for (const key of baseKeys) {
				issues.push({ locale, key, kind: "missing-key" });
			}
			continue;
		}
		for (const key of baseKeys) {
			const val = messages[key];
			if (val === undefined || val.trim().length === 0) {
				issues.push({ locale, key, kind: "missing-key" });
				continue;
			}
			const expectedPh = extractPlaceholders(baseMessages[key] ?? "");
			const actualPh = extractPlaceholders(val);
			if (expectedPh.join(",") !== actualPh.join(",")) {
				issues.push({
					locale,
					key,
					kind: "placeholder-mismatch",
					expectedPlaceholders: expectedPh,
					actualPlaceholders: actualPh,
				});
			}
		}
		for (const key of Object.keys(messages)) {
			if (!baseKeySet.has(key)) {
				issues.push({ locale, key, kind: "extra-key" });
			}
		}
	}

	return {
		ok: issues.length === 0,
		baseLocale: baseTag,
		checkedLocales,
		keyCount: baseKeys.length,
		issues,
	};
}
