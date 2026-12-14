import { isTauriRuntime } from "../api/tauri.ts";

export const DEFAULT_DESKTOP_ZOOM = 1.4;
export const MIN_DESKTOP_ZOOM = 0.8;
export const MAX_DESKTOP_ZOOM = 2.2;
export const DESKTOP_ZOOM_STEP = 0.1;
export const DESKTOP_ZOOM_STORAGE_KEY = "ultron.workbench.desktopZoom";

export type ZoomShortcutAction = "in" | "out" | "reset" | null;

export function clampDesktopZoom(value: number): number {
  if (!Number.isFinite(value)) {
    return DEFAULT_DESKTOP_ZOOM;
  }
  const clamped = Math.min(MAX_DESKTOP_ZOOM, Math.max(MIN_DESKTOP_ZOOM, value));
  return Math.round(clamped * 100) / 100;
}

export function stepDesktopZoom(current: number, direction: "in" | "out"): number {
  const delta = direction === "in" ? DESKTOP_ZOOM_STEP : -DESKTOP_ZOOM_STEP;
  return clampDesktopZoom(clampDesktopZoom(current) + delta);
}

export function formatZoomPercent(zoom: number): string {
  return `${Math.round(zoom * 100)}%`;
}

export function resolveZoomShortcutAction(event: {
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  key: string;
  code?: string;
}): ZoomShortcutAction {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) {
    return null;
  }
  if (event.key === "+" || event.key === "=" || event.code === "Equal" || event.code === "NumpadAdd") {
    return "in";
  }
  if (event.key === "-" || event.key === "_" || event.code === "Minus" || event.code === "NumpadSubtract") {
    return "out";
  }
  if (event.key === "0" || event.code === "Digit0" || event.code === "Numpad0") {
    return "reset";
  }
  return null;
}

export function readSavedDesktopZoom(storage?: Pick<Storage, "getItem"> | null): number | null {
  try {
    const raw = (storage === undefined ? localStorage : storage)?.getItem(DESKTOP_ZOOM_STORAGE_KEY);
    if (raw == null || raw.trim() === "") {
      return null;
    }
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? clampDesktopZoom(parsed) : null;
  } catch (err) {
    console.warn("desktop zoom: storage unreadable, ignoring saved zoom", err);
    return null;
  }
}

export async function getInitialDesktopZoom(): Promise<number> {
  if (!isTauriRuntime()) {
    return DEFAULT_DESKTOP_ZOOM;
  }
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    return clampDesktopZoom(await invoke<number>("get_initial_zoom"));
  } catch (err) {
    console.warn("desktop zoom: initial zoom unavailable, using default", err);
    return DEFAULT_DESKTOP_ZOOM;
  }
}

export function writeSavedDesktopZoom(zoom: number, storage?: Pick<Storage, "setItem"> | null): void {
  try {
    (storage === undefined ? localStorage : storage)?.setItem(
      DESKTOP_ZOOM_STORAGE_KEY,
      String(clampDesktopZoom(zoom)),
    );
  } catch (err) {
    console.warn("desktop zoom: storage unwritable, zoom not persisted", err);
  }
}

export async function applyDesktopZoom(zoom: number): Promise<void> {
  if (!isTauriRuntime()) {
    return;
  }
  const { getCurrentWebview } = await import("@tauri-apps/api/webview");
  await getCurrentWebview().setZoom(clampDesktopZoom(zoom));
}
