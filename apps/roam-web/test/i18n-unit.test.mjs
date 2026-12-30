import assert from "node:assert/strict";
import test from "node:test";
import {
	BUILTIN_CATALOG_LIST,
	CatalogStore,
	PINNED_LOCALES,
	PSEUDO_LOCALE,
	buildFallbackChain,
	extractPlaceholders,
	formatDate,
	formatKeyLabel,
	formatNumber,
	formatPlural,
	normalizeLocaleTag,
	pseudoLocalize,
	resolveDirection,
	validateCatalogParity,
} from "../../../packages/roam-sdk/src/catalog/index.ts";
import { createBrowserLocalePersistence, createI18nRuntime } from "../src/i18n/index.ts";

const RAW_KEY_RE = /^pi\.[a-z0-9_-]+(?:\.[a-z0-9_-]+)+$/i;

test("catalog parity: all 8 pinned locales have 100% key and placeholder parity against en", () => {
	assert.deepEqual(PINNED_LOCALES, ["en", "de", "es", "fr", "ja", "ko", "zh-Hans", "zh-Hant"]);
	const report = validateCatalogParity(BUILTIN_CATALOG_LIST, "en");
	assert.equal(report.ok, true, `Parity issues: ${JSON.stringify(report.issues)}`);
	assert.equal(report.checkedLocales.length, 8);
	assert.ok(report.keyCount >= 100, `Expected >= 100 keys, got ${report.keyCount}`);

	const store = new CatalogStore();
	for (const locale of PINNED_LOCALES) {
		for (const pluginId of ["pi.home", "pi.coding", "pi.files", "pi.things", "pi.translations", "pi.backup"]) {
			const entry = store.getPluginText(pluginId, locale);
			assert.ok(entry.title.length > 0, `Empty plugin title for ${locale}/${pluginId}`);
			assert.equal(RAW_KEY_RE.test(entry.title), false, `Raw key leaked in plugin title ${locale}/${pluginId}`);
		}
	}
});

test("validateCatalogParity detects missing keys, extra keys, and placeholder mismatches", () => {
	const broken = [
		{ locale: "en", messages: { "pi.test.hello": "Hello {name}", "pi.test.bye": "Bye" } },
		{ locale: "de", messages: { "pi.test.hello": "Hallo {wrong}", "pi.test.extra": "Extra" } },
	];
	const report = validateCatalogParity(broken, "en");
	assert.equal(report.ok, false);
	const kinds = new Set(report.issues.map((i) => i.kind));
	assert.ok(kinds.has("missing-key"));
	assert.ok(kinds.has("extra-key"));
	assert.ok(kinds.has("placeholder-mismatch"));
});

test("deterministic fallback chain and never emitting raw dotted message IDs", () => {
	assert.deepEqual(buildFallbackChain("zh-Hans-SG"), ["zh-Hans-SG", "zh-Hans", "zh", "en"]);
	assert.deepEqual(buildFallbackChain("de_AT"), ["de-AT", "de", "en"]);
	assert.deepEqual(buildFallbackChain("ar-SA"), ["ar-SA", "ar", "en"]);
	assert.deepEqual(buildFallbackChain("xx-Unknown"), ["xx-unknown", "xx", "en"]);
	assert.equal(normalizeLocaleTag("zh_CN"), "zh-Hans");
	assert.equal(normalizeLocaleTag("zh_TW"), "zh-Hant");

	const diagnostics = [];
	const store = new CatalogStore({
		initialLocale: "zh-Hans-SG",
		onDiagnostic: (ev) => diagnostics.push(ev),
	});

	const sgHome = store.resolveMessage("pi.home.title");
	assert.equal(sgHome.resolvedLocale, "zh-Hans");
	assert.equal(sgHome.text, "首页");
	assert.equal(sgHome.fallbackUsed, true);

	const unknownRes = store.resolveMessage("pi.home.title", { locale: "zz-ZZ" });
	assert.equal(unknownRes.resolvedLocale, "en");
	assert.equal(unknownRes.text, "Home");

	const missing = store.resolveMessage("pi.shell.deep.neverDefinedKey");
	assert.equal(missing.missingKey, true);
	assert.equal(RAW_KEY_RE.test(missing.text), false, `Must never emit raw key, got: ${missing.text}`);
	assert.equal(missing.text, "Never Defined Key");

	const missingWithDefault = store.resolveMessage("pi.shell.custom.missing", { defaultText: "Host fallback" });
	assert.equal(missingWithDefault.text, "Host fallback");
	assert.ok(diagnostics.some((d) => d.kind === "missing-key"));
});

test("host-supplied strings, pseudo-localization, long strings, and RTL directionality", () => {
	const store = new CatalogStore({ initialLocale: "en" });
	store.registerHostStrings("en", { "pi.host.banner": "Enterprise host: {org}" });
	store.registerHostStrings("de", { "pi.host.banner": "Unternehmens-Host: {org}" });

	assert.equal(store.t("pi.host.banner", { org: "Acme" }), "Enterprise host: Acme");
	store.setLocale("de");
	assert.equal(store.t("pi.host.banner", { org: "Acme" }), "Unternehmens-Host: Acme");

	const pseudo = pseudoLocalize("Active subscriptions: {count}");
	assert.ok(pseudo.includes("{count}"), `Placeholder corrupted in pseudo: ${pseudo}`);
	assert.notEqual(pseudo, "Active subscriptions: {count}");
	assert.deepEqual(extractPlaceholders(pseudo), ["count"]);

	store.setLocale(PSEUDO_LOCALE);
	const pseudoResolved = store.t("pi.shell.metrics.subs", { count: 42 });
	assert.ok(pseudoResolved.includes("42"));
	assert.ok(pseudoResolved.startsWith("[") && pseudoResolved.endsWith("!!]"));

	// Long string handling
	const longOrg = "X".repeat(240);
	const longText = store.resolveMessage("pi.host.banner", { locale: "en", params: { org: longOrg } }).text;
	assert.ok(longText.includes(longOrg));
	assert.equal(RAW_KEY_RE.test(longText), false);

	assert.equal(resolveDirection("ar"), "rtl");
	assert.equal(resolveDirection("ar-SA"), "rtl");
	assert.equal(resolveDirection("he"), "rtl");
	assert.equal(resolveDirection("en"), "ltr");
	assert.equal(resolveDirection("ja"), "ltr");

	const rtlSnap = store.setLocale("ar-SA");
	assert.equal(rtlSnap.dir, "rtl");
	assert.equal(store.t("pi.home.title"), "Home");
});

test("plurals, dates, numbers, and key labels across locales", () => {
	const forms = { zero: "No items", one: "{count} item", other: "{count} items" };
	assert.equal(formatPlural("en", 0, forms), "No items");
	assert.equal(formatPlural("en", 1, forms), "1 item");
	assert.equal(formatPlural("en", 5, forms), "5 items");
	assert.ok(formatPlural("pseudo", 3, forms).includes("3"));

	const sampleDate = Date.UTC(2026, 11, 30, 14, 5, 0);
	for (const locale of PINNED_LOCALES) {
		const renderedDate = formatDate(locale, sampleDate, { dateStyle: "short", timeZone: "UTC" });
		assert.ok(renderedDate.length > 0, `Empty date for ${locale}`);
		const renderedNum = formatNumber(locale, 12345.67);
		assert.ok(renderedNum.length > 0, `Empty number for ${locale}`);
		const chord = formatKeyLabel(locale, "Shift+Enter");
		assert.ok(chord.includes("+"), `Key label missing separator for ${locale}: ${chord}`);
	}
	assert.equal(formatKeyLabel("de", "Ctrl+Shift+ArrowLeft"), "Strg+Umschalt+Links");
	assert.equal(formatKeyLabel("fr", "Shift+Enter"), "Maj+Entrée");
	assert.equal(formatKeyLabel("ja", "Space+ArrowUp"), "スペース+上");
});

test("locale persistence, unloaded facets, and out-of-order async bundle load generations", async () => {
	const mem = new Map();
	const storage = {
		getItem: (k) => (mem.has(k) ? mem.get(k) : null),
		setItem: (k, v) => mem.set(k, v),
		removeItem: (k) => mem.delete(k),
	};
	const persistence = createBrowserLocalePersistence(storage);
	const runtime1 = createI18nRuntime({ persistence, syncDocument: false });
	runtime1.setLocale("ja");
	assert.equal(storage.getItem("roam.locale.choice"), "ja");

	const runtime2 = createI18nRuntime({ persistence, syncDocument: false });
	assert.equal(runtime2.getSnapshot().locale, "ja");

	// Unloaded facet receives nothing until markLoaded(), then immediately gets active locale
	const events = [];
	const facet = runtime2.registerFacet(
		"pane-lazy-1",
		(ev) => events.push(ev),
		{ loaded: false },
	);
	assert.equal(events.length, 0);
	runtime2.setLocale("ko");
	assert.equal(events.length, 0);
	facet.markLoaded();
	assert.equal(events.length, 1);
	assert.equal(events[0].locale, "ko");
	runtime2.setLocale("fr");
	assert.equal(events.length, 2);
	assert.equal(events[1].locale, "fr");
	facet.dispose();

	// Out-of-order async locale load: stale generation must NOT overwrite newer locale
	let resolveSlow;
	const slowPromise = runtime2.switchLocaleAsync(
		"de",
		() =>
			new Promise((resolve) => {
				resolveSlow = () => resolve({ locale: "de", messages: { "pi.home.title": "Startseite" } });
			}),
	);
	const fastResult = await runtime2.switchLocaleAsync("es", async () => ({
		locale: "es",
		messages: { "pi.home.title": "Inicio" },
	}));
	assert.equal(fastResult.applied, true);
	assert.equal(runtime2.getSnapshot().locale, "es");

	resolveSlow();
	const slowResult = await slowPromise;
	assert.equal(slowResult.applied, false);
	assert.equal(runtime2.getSnapshot().locale, "es");
});
