export type KeyPlatform = "mac" | "windows-linux";

export type KeyboardEventLike = {
	readonly key: string;
	readonly code?: string;
	readonly ctrlKey?: boolean;
	readonly metaKey?: boolean;
	readonly altKey?: boolean;
	readonly shiftKey?: boolean;
	readonly isComposing?: boolean;
	readonly keyCode?: number;
	readonly target?: EventTarget | null;
	readonly preventDefault?: () => void;
	readonly stopPropagation?: () => void;
};

const MODIFIER_KEYS = new Set(["control", "ctrl", "shift", "alt", "meta", "os", "super", "command", "cmd"]);

const RESERVED_CHORDS = new Set([
	"mod+w",
	"mod+t",
	"mod+n",
	"mod+r",
	"mod+l",
	"mod+q",
	"mod+shift+n",
	"mod+shift+t",
	"ctrl+w",
	"ctrl+t",
	"ctrl+n",
	"ctrl+r",
	"ctrl+l",
	"ctrl+q",
	"meta+w",
	"meta+t",
	"meta+n",
	"meta+r",
	"meta+l",
	"meta+q",
	"meta+tab",
	"alt+f4",
	"f5",
	"f12",
]);

export function detectPlatform(): KeyPlatform {
	const nav = globalThis.navigator;
	const ua = nav?.platform || nav?.userAgent || "";
	return /mac|iphone|ipad|ipod/i.test(ua) ? "mac" : "windows-linux";
}

function canonicalKeyName(token: string): string {
	switch (token) {
		case "esc":
			return "escape";
		case "return":
			return "enter";
		case "spacebar":
		case " ":
			return "space";
		case "comma":
			return ",";
		case "period":
			return ".";
		case "plus":
			return "+";
		case "up":
		case "arrowup":
			return "arrowup";
		case "down":
		case "arrowdown":
			return "arrowdown";
		case "left":
		case "arrowleft":
			return "arrowleft";
		case "right":
		case "arrowright":
			return "arrowright";
		default:
			return token;
	}
}

export function normalizeChord(raw: string): string | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;

	let hasMod = false;
	let hasCtrl = false;
	let hasAlt = false;
	let hasShift = false;
	let hasMeta = false;
	let mainKey: string | null = null;

	for (const part of trimmed.split("+")) {
		const token = part.trim().toLowerCase();
		if (!token) return null;
		if (token === "mod" || token === "cmdorctrl" || token === "primary") {
			hasMod = true;
		} else if (token === "ctrl" || token === "control") {
			hasCtrl = true;
		} else if (token === "alt" || token === "option" || token === "opt") {
			hasAlt = true;
		} else if (token === "shift") {
			hasShift = true;
		} else if (token === "meta" || token === "cmd" || token === "command" || token === "super" || token === "win") {
			hasMeta = true;
		} else {
			if (mainKey !== null) return null;
			mainKey = canonicalKeyName(token);
		}
	}

	if (!mainKey) return null;
	const parts: string[] = [];
	if (hasMod) parts.push("mod");
	if (hasCtrl) parts.push("ctrl");
	if (hasAlt) parts.push("alt");
	if (hasShift) parts.push("shift");
	if (hasMeta) parts.push("meta");
	parts.push(mainKey);
	return parts.join("+");
}

export function resolveChordForPlatform(chord: string, platform: KeyPlatform): string | null {
	const norm = normalizeChord(chord);
	if (!norm) return null;
	const replaced = platform === "mac" ? norm.replace("mod+", "meta+") : norm.replace("mod+", "ctrl+");
	return normalizeChord(replaced);
}

export function formatChordForPlatform(chord: string, platform: KeyPlatform): string {
	const norm = normalizeChord(chord);
	if (!norm) return chord;
	const parts = norm.split("+");
	return parts
		.map((part) => {
			if (part === "mod") return platform === "mac" ? "⌘" : "Ctrl";
			if (part === "meta") return platform === "mac" ? "⌘" : "Super";
			if (part === "ctrl") return platform === "mac" ? "⌃" : "Ctrl";
			if (part === "alt") return platform === "mac" ? "⌥" : "Alt";
			if (part === "shift") return platform === "mac" ? "⇧" : "Shift";
			if (part === "escape") return "Esc";
			return part.length === 1 ? part.toUpperCase() : part[0].toUpperCase() + part.slice(1);
		})
		.join(platform === "mac" ? "" : "+");
}

export function isReservedChord(chord: string): boolean {
	const norm = normalizeChord(chord);
	if (!norm) return true;
	return RESERVED_CHORDS.has(norm);
}

export function isComposingEvent(event: KeyboardEventLike): boolean {
	return event.isComposing === true || event.keyCode === 229 || event.key === "Process";
}

export function isEditableTarget(target: EventTarget | null | undefined): boolean {
	if (!target || typeof target !== "object") return false;
	const el = target as {
		readonly tagName?: string;
		readonly isContentEditable?: boolean;
		readonly getAttribute?: (name: string) => string | null;
	};
	if (el.isContentEditable === true) return true;
	const tag = el.tagName?.toLowerCase();
	if (tag === "input" || tag === "textarea" || tag === "select") return true;
	const ce = el.getAttribute?.("contenteditable");
	return ce === "" || ce === "true" || ce === "plaintext-only";
}

export function chordFromKeyboardEvent(event: KeyboardEventLike, platform: KeyPlatform = detectPlatform()): string | null {
	if (isComposingEvent(event)) return null;
	const rawKey = event.key?.toLowerCase();
	if (!rawKey || MODIFIER_KEYS.has(rawKey)) return null;

	const key = canonicalKeyName(rawKey);
	const parts: string[] = [];
	const primary = platform === "mac" ? Boolean(event.metaKey) : Boolean(event.ctrlKey);
	if (primary) parts.push("mod");
	if (platform === "mac" && event.ctrlKey) parts.push("ctrl");
	if (event.altKey) parts.push("alt");
	if (event.shiftKey) parts.push("shift");
	if (platform !== "mac" && event.metaKey) parts.push("meta");
	parts.push(key);
	return normalizeChord(parts.join("+"));
}
