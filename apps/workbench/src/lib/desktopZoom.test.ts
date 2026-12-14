import assert from "node:assert/strict";
import { test } from "node:test";
import {
  DEFAULT_DESKTOP_ZOOM,
  DESKTOP_ZOOM_STORAGE_KEY,
  MAX_DESKTOP_ZOOM,
  MIN_DESKTOP_ZOOM,
  clampDesktopZoom,
  formatZoomPercent,
  readSavedDesktopZoom,
  resolveZoomShortcutAction,
  stepDesktopZoom,
  writeSavedDesktopZoom,
} from "./desktopZoom.ts";

const keys = { ctrlKey: true, metaKey: false, altKey: false };

test("clamp handles non-finite, bounds and rounding", () => {
  assert.equal(clampDesktopZoom(NaN), DEFAULT_DESKTOP_ZOOM);
  assert.equal(clampDesktopZoom(Infinity), DEFAULT_DESKTOP_ZOOM);
  assert.equal(clampDesktopZoom(0.1), MIN_DESKTOP_ZOOM);
  assert.equal(clampDesktopZoom(5), MAX_DESKTOP_ZOOM);
  assert.equal(clampDesktopZoom(1.2345), 1.23);
});

test("step moves by 0.1 and stops at the bounds", () => {
  assert.equal(stepDesktopZoom(1.4, "in"), 1.5);
  assert.equal(stepDesktopZoom(1.4, "out"), 1.3);
  assert.equal(stepDesktopZoom(MAX_DESKTOP_ZOOM, "in"), MAX_DESKTOP_ZOOM);
  assert.equal(stepDesktopZoom(MIN_DESKTOP_ZOOM, "out"), MIN_DESKTOP_ZOOM);
});

test("format renders a percentage", () => {
  assert.equal(formatZoomPercent(1.4), "140%");
  assert.equal(formatZoomPercent(0.8), "80%");
  assert.equal(formatZoomPercent(2.2), "220%");
});

test("shortcut resolution", () => {
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "+" }), "in");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "=" }), "in");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "x", code: "NumpadAdd" }), "in");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "-" }), "out");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "_" }), "out");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "x", code: "NumpadSubtract" }), "out");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "0" }), "reset");
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "x", code: "Numpad0" }), "reset");
  assert.equal(resolveZoomShortcutAction({ ...keys, ctrlKey: false, metaKey: true, key: "+" }), "in");
  assert.equal(resolveZoomShortcutAction({ ...keys, ctrlKey: false, key: "+" }), null);
  assert.equal(resolveZoomShortcutAction({ ...keys, altKey: true, key: "+" }), null);
  assert.equal(resolveZoomShortcutAction({ ...keys, key: "a" }), null);
});

test("storage read/write tolerate missing, invalid and throwing storage", () => {
  const store = new Map<string, string>();
  const storage = {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => void store.set(key, value),
  };
  assert.equal(readSavedDesktopZoom(storage), null);
  store.set(DESKTOP_ZOOM_STORAGE_KEY, "  ");
  assert.equal(readSavedDesktopZoom(storage), null);
  writeSavedDesktopZoom(1.7, storage);
  assert.equal(store.get(DESKTOP_ZOOM_STORAGE_KEY), "1.7");
  assert.equal(readSavedDesktopZoom(storage), 1.7);
  store.set(DESKTOP_ZOOM_STORAGE_KEY, "garbage");
  assert.equal(readSavedDesktopZoom(storage), null);
  store.set(DESKTOP_ZOOM_STORAGE_KEY, "99");
  assert.equal(readSavedDesktopZoom(storage), MAX_DESKTOP_ZOOM);
  const throwing = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
  };
  assert.equal(readSavedDesktopZoom(throwing), null);
  assert.doesNotThrow(() => writeSavedDesktopZoom(1.5, throwing));
  assert.equal(readSavedDesktopZoom(null), null);
});

function rng(seed: number) {
  let state = (seed + 1) * 2654435761;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

test("stateful fuzz: 50 seeds x 10k operations keep every invariant", () => {
  for (let seed = 0; seed < 50; seed++) {
    const next = rng(seed);
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    };
    let zoom = DEFAULT_DESKTOP_ZOOM;
    for (let op = 0; op < 10_000; op++) {
      const before = zoom;
      const pick = next();
      if (pick < 0.4) {
        zoom = stepDesktopZoom(zoom, "in");
        assert.ok(zoom >= before, `seed ${seed} op ${op}: step in decreased zoom`);
      } else if (pick < 0.8) {
        zoom = stepDesktopZoom(zoom, "out");
        assert.ok(zoom <= before, `seed ${seed} op ${op}: step out increased zoom`);
      } else if (pick < 0.9) {
        zoom = DEFAULT_DESKTOP_ZOOM;
        assert.equal(zoom, 1.4, `seed ${seed} op ${op}: reset`);
      } else {
        const raw = (next() - 0.5) * 20;
        zoom = clampDesktopZoom(raw);
        assert.equal(clampDesktopZoom(zoom), zoom, `seed ${seed} op ${op}: clamp not idempotent`);
      }
      assert.ok(Number.isFinite(zoom) && zoom >= MIN_DESKTOP_ZOOM && zoom <= MAX_DESKTOP_ZOOM, `seed ${seed} op ${op}: ${zoom}`);
      writeSavedDesktopZoom(zoom, storage);
      assert.equal(readSavedDesktopZoom(storage), zoom, `seed ${seed} op ${op}: storage round trip`);
    }
  }
});
