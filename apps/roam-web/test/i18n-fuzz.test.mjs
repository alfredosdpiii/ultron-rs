import assert from "node:assert/strict";
import test from "node:test";
import {
	BUILTIN_CATALOG_LIST,
	CatalogStore,
	PINNED_LOCALES,
	PSEUDO_LOCALE,
	formatKeyLabel,
	formatPlural,
	resolveDirection,
	validateCatalogParity,
} from "../../../packages/roam-sdk/src/catalog/index.ts";

const SEEDS = 64;
const OPS_PER_SEED = 256; // 64 * 256 = 16,384 ops
const RAW_KEY_RE = /^pi\.[a-z0-9_-]+(?:\.[a-z0-9_-]+)+$/i;

function makeRng(seed) {
	let state = (seed >>> 0) || 1;
	return () => {
		state ^= state << 13;
		state ^= state >>> 17;
		state ^= state << 5;
		return (state >>> 0) / 0x100000000;
	};
}

function pick(rng, arr) {
	return arr[Math.floor(rng() * arr.length)];
}

test("stateful i18n fuzzer: >= 64 seeds, >= 16,000 ops, 0 invariant violations", async () => {
	const parity = validateCatalogParity(BUILTIN_CATALOG_LIST, "en");
	assert.equal(parity.ok, true, "Base catalog parity must hold before fuzzing");

	const localePool = [
		...PINNED_LOCALES,
		PSEUDO_LOCALE,
		"zh-Hans-SG",
		"de-AT",
		"fr-CA",
		"ar-SA",
		"he",
		"xx-ZZ",
	];
	const knownKeys = Object.keys(BUILTIN_CATALOG_LIST[0].messages);
	const missingKeys = [
		"pi.shell.unknown.missingOne",
		"pi.coding.futureFeature.label",
		"pi.share.nonExistent.dialogTitle",
	];

	let totalOps = 0;

	for (let seed = 1; seed <= SEEDS; seed++) {
		const rng = makeRng(seed * 7919 + 17);
		const store = new CatalogStore({ initialLocale: "en" });
		const paneStates = new Map();
		const pendingResolvers = [];
		const pendingPromises = [];

		for (let step = 0; step < OPS_PER_SEED; step++) {
			totalOps += 1;
			const action = Math.floor(rng() * 8);

			if (action === 0) {
				const nextLoc = pick(rng, localePool);
				const snap = store.setLocale(nextLoc);
				assert.equal(snap.dir, resolveDirection(nextLoc));
			} else if (action === 1) {
				const nextLoc = pick(rng, localePool);
				const p = store.switchLocaleAsync(
					nextLoc,
					() =>
						new Promise((resolve) => {
							pendingResolvers.push(() => resolve({ locale: nextLoc, messages: {} }));
						}),
				);
				pendingPromises.push(p);
			} else if (action === 2 && pendingResolvers.length > 0) {
				const idx = Math.floor(rng() * pendingResolvers.length);
				const fn = pendingResolvers.splice(idx, 1)[0];
				fn();
				await Promise.resolve();
			} else if (action === 3) {
				// Mount / split pane facet (loaded or unloaded)
				const paneId = `pane-${Math.floor(rng() * 12)}`;
				if (paneStates.has(paneId)) {
					paneStates.get(paneId).handle.dispose();
					paneStates.delete(paneId);
				}
				const loaded = rng() > 0.35;
				const rec = { loaded, locale: null, gen: 0, handle: null };
				rec.handle = store.registerFacet(
					paneId,
					(ev) => {
						rec.locale = ev.locale;
						rec.gen = ev.generation;
					},
					{ loaded },
				);
				paneStates.set(paneId, rec);
			} else if (action === 4 && paneStates.size > 0) {
				// Mark an unloaded facet as loaded
				const keys = [...paneStates.keys()];
				const rec = paneStates.get(pick(rng, keys));
				if (!rec.loaded) {
					rec.loaded = true;
					rec.handle.markLoaded();
				}
			} else if (action === 5) {
				// Resolve known key with long string / numeric params + deterministic check
				const reqLoc = pick(rng, localePool);
				const key = pick(rng, knownKeys);
				const longStr = "L".repeat(1 + Math.floor(rng() * 96));
				const params = {
					count: Math.floor(rng() * 50),
					generation: Math.floor(rng() * 10),
					mode: "navigation-api",
					topic: longStr,
					plugin: "pi.coding",
					path: "/coding",
					project: longStr,
					model: "gpt-test",
					status: "active",
					folder: "/repo",
					key: "theme",
					action: "approved",
					locale: reqLoc,
					pane: "1",
				};
				const r1 = store.resolveMessage(key, { locale: reqLoc, params });
				const r2 = store.resolveMessage(key, { locale: reqLoc, params });
				assert.equal(r1.text, r2.text, "Fallback resolution must be deterministic");
				assert.equal(r1.resolvedLocale, r2.resolvedLocale);
				assert.equal(RAW_KEY_RE.test(r1.text), false, `Raw key emitted: ${r1.text}`);
			} else if (action === 6) {
				// Resolve missing key -> must NEVER emit raw dotted key
				const reqLoc = pick(rng, localePool);
				const missingKey = pick(rng, missingKeys);
				const r1 = store.resolveMessage(missingKey, { locale: reqLoc });
				const r2 = store.resolveMessage(missingKey, { locale: reqLoc });
				assert.equal(r1.text, r2.text);
				assert.equal(r1.missingKey, true);
				assert.equal(RAW_KEY_RE.test(r1.text), false, `Missing key leaked raw ID: ${r1.text}`);
				assert.ok(r1.text.length > 0);
			} else {
				// Plural + key label formatting under current locale
				const cur = store.getLocale();
				const pText = formatPlural(cur, Math.floor(rng() * 5), { zero: "0", one: "{count} pane", other: "{count} panes" });
				const kText = formatKeyLabel(cur, "Ctrl+Shift+ArrowRight");
				assert.ok(pText.length > 0);
				assert.ok(kText.length > 0);
			}

			// Invariant check: every loaded facet matches store's active locale & generation
			if (store.getSnapshot().pendingLocale === null) {
				const snap = store.getSnapshot();
				for (const [paneId, rec] of paneStates) {
					if (rec.loaded) {
						assert.equal(
							rec.locale,
							snap.locale,
							`Seed ${seed} step ${step}: pane ${paneId} locale ${rec.locale} != ${snap.locale}`,
						);
						assert.equal(
							rec.gen,
							snap.generation,
							`Seed ${seed} step ${step}: pane ${paneId} gen ${rec.gen} != ${snap.generation}`,
						);
					}
				}
			}
		}

		while (pendingResolvers.length > 0) {
			const fn = pendingResolvers.shift();
			fn();
		}
		await Promise.all(pendingPromises);
		for (const rec of paneStates.values()) {
			rec.handle.dispose();
		}
	}

	assert.ok(totalOps >= 16000, `Expected >= 16000 ops, ran ${totalOps}`);
});
