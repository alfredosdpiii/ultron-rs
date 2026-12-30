import type { MessageParams } from "../v1/web.ts";
import { DEFAULT_LOCALE, PSEUDO_LOCALE, normalizeLocaleTag } from "./locales.ts";
import type { PluralCategory, PluralForms } from "./types.ts";

const PLACEHOLDER_RE = /\{([a-zA-Z0-9_]+)\}/g;

const PSEUDO_MAP: Readonly<Record<string, string>> = {
	a: "á", b: "ƀ", c: "ç", d: "đ", e: "é", f: "ƒ", g: "ĝ", h: "ĥ", i: "í", j: "ĵ",
	k: "ķ", l: "ĺ", m: "ɱ", n: "ñ", o: "ó", p: "ƥ", q: "ʠ", r: "ŕ", s: "ş", t: "ŧ",
	u: "ú", v: "ṽ", w: "ŵ", x: "ẋ", y: "ý", z: "ž",
	A: "Á", B: "Ɓ", C: "Ç", D: "Đ", E: "É", F: "Ƒ", G: "Ĝ", H: "Ĥ", I: "Í", J: "Ĵ",
	K: "Ķ", L: "Ĺ", M: "Ɱ", N: "Ñ", O: "Ó", P: "Ƥ", Q: "Ɋ", R: "Ŕ", S: "Ş", T: "Ŧ",
	U: "Ú", V: "Ṽ", W: "Ŵ", X: "Ẋ", Y: "Ý", Z: "Ž",
};

const KEY_LABELS: Readonly<Record<string, Readonly<Record<string, string>>>> = {
	en: {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Shift", Meta: "Cmd",
		Enter: "Enter", Escape: "Esc", Esc: "Esc", Space: "Space", Tab: "Tab",
		Backspace: "Backspace", Delete: "Delete",
		ArrowLeft: "Left", ArrowRight: "Right", ArrowUp: "Up", ArrowDown: "Down",
	},
	de: {
		Mod: "Befehl/Strg", Ctrl: "Strg", Alt: "Alt", Shift: "Umschalt", Meta: "Befehl",
		Enter: "Eingabe", Escape: "Esc", Esc: "Esc", Space: "Leertaste", Tab: "Tab",
		Backspace: "Rücktaste", Delete: "Entf",
		ArrowLeft: "Links", ArrowRight: "Rechts", ArrowUp: "Hoch", ArrowDown: "Runter",
	},
	es: {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Mayús", Meta: "Cmd",
		Enter: "Intro", Escape: "Esc", Esc: "Esc", Space: "Espacio", Tab: "Tab",
		Backspace: "Retroceso", Delete: "Supr",
		ArrowLeft: "Izquierda", ArrowRight: "Derecha", ArrowUp: "Arriba", ArrowDown: "Abajo",
	},
	fr: {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Maj", Meta: "Cmd",
		Enter: "Entrée", Escape: "Échap", Esc: "Échap", Space: "Espace", Tab: "Tab",
		Backspace: "Retour arrière", Delete: "Suppr",
		ArrowLeft: "Gauche", ArrowRight: "Droite", ArrowUp: "Haut", ArrowDown: "Bas",
	},
	ja: {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Shift", Meta: "Cmd",
		Enter: "Enter", Escape: "Esc", Esc: "Esc", Space: "スペース", Tab: "Tab",
		Backspace: "Backspace", Delete: "削除",
		ArrowLeft: "左", ArrowRight: "右", ArrowUp: "上", ArrowDown: "下",
	},
	ko: {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Shift", Meta: "Cmd",
		Enter: "엔터", Escape: "Esc", Esc: "Esc", Space: "스페이스", Tab: "Tab",
		Backspace: "백스페이스", Delete: "삭제",
		ArrowLeft: "왼쪽", ArrowRight: "오른쪽", ArrowUp: "위", ArrowDown: "아래",
	},
	"zh-Hans": {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Shift", Meta: "Cmd",
		Enter: "回车", Escape: "Esc", Esc: "Esc", Space: "空格", Tab: "Tab",
		Backspace: "退格", Delete: "删除",
		ArrowLeft: "左", ArrowRight: "右", ArrowUp: "上", ArrowDown: "下",
	},
	"zh-Hant": {
		Mod: "Cmd/Ctrl", Ctrl: "Ctrl", Alt: "Alt", Shift: "Shift", Meta: "Cmd",
		Enter: "輸入", Escape: "Esc", Esc: "Esc", Space: "空白鍵", Tab: "Tab",
		Backspace: "退格", Delete: "刪除",
		ArrowLeft: "左", ArrowRight: "右", ArrowUp: "上", ArrowDown: "下",
	},
};

const dateFormatCache = new Map<string, Intl.DateTimeFormat>();
const numberFormatCache = new Map<string, Intl.NumberFormat>();
const pluralRulesCache = new Map<string, Intl.PluralRules>();

export function extractPlaceholders(template: string): readonly string[] {
	const found = new Set<string>();
	for (const match of template.matchAll(PLACEHOLDER_RE)) {
		if (match[1]) found.add(match[1]);
	}
	return [...found].sort();
}

export function interpolateMessage(
	template: string,
	params?: MessageParams,
	onMissingPlaceholder?: (name: string) => void,
): string {
	return template.replace(PLACEHOLDER_RE, (_match, name: string) => {
		if (!params || !Object.prototype.hasOwnProperty.call(params, name)) {
			onMissingPlaceholder?.(name);
			return "";
		}
		return String(params[name]);
	});
}

export function pseudoLocalize(text: string): string {
	let out = "";
	let index = 0;
	while (index < text.length) {
		if (text[index] === "{") {
			const end = text.indexOf("}", index + 1);
			if (end > index + 1) {
				out += text.slice(index, end + 1);
				index = end + 1;
				continue;
			}
		}
		const ch = text[index] ?? "";
		out += PSEUDO_MAP[ch] ?? ch;
		index += 1;
	}
	return `[${out} !!]`;
}

export function humanizeMissingKey(key: string): string {
	const cleaned = key.trim();
	if (!cleaned) return "Unavailable";
	const segments = cleaned.split(".").filter((seg) => seg.length > 0);
	const tail = segments.length > 0 ? segments[segments.length - 1] ?? cleaned : cleaned;
	const spaced = tail
		.replace(/([a-z0-9])([A-Z])/g, "$1 $2")
		.replace(/[-_]+/g, " ")
		.trim();
	if (!spaced) return "Unavailable";
	return spaced[0].toUpperCase() + spaced.slice(1);
}

function getPluralRules(locale: string): Intl.PluralRules {
	const tag = locale === PSEUDO_LOCALE ? DEFAULT_LOCALE : normalizeLocaleTag(locale);
	let rules = pluralRulesCache.get(tag);
	if (!rules) {
		try {
			rules = new Intl.PluralRules(tag);
		} catch {
			rules = new Intl.PluralRules(DEFAULT_LOCALE);
		}
		pluralRulesCache.set(tag, rules);
	}
	return rules;
}

export function formatPlural(
	locale: string,
	count: number,
	forms: PluralForms,
	params?: MessageParams,
): string {
	const normalized = normalizeLocaleTag(locale);
	const category = getPluralRules(normalized).select(count) as PluralCategory;
	const template = (count === 0 && forms.zero !== undefined ? forms.zero : forms[category]) ?? forms.other;
	const transformed = normalized === PSEUDO_LOCALE ? pseudoLocalize(template) : template;
	return interpolateMessage(transformed, { ...params, count });
}

export function formatDate(
	locale: string,
	value: Date | number | string,
	options: Intl.DateTimeFormatOptions = { dateStyle: "medium", timeStyle: "short" },
): string {
	const normalized = normalizeLocaleTag(locale);
	const intlLocale = normalized === PSEUDO_LOCALE ? DEFAULT_LOCALE : normalized;
	const cacheKey = `${intlLocale}|${JSON.stringify(options)}`;
	let fmt = dateFormatCache.get(cacheKey);
	if (!fmt) {
		try {
			fmt = new Intl.DateTimeFormat(intlLocale, options);
		} catch {
			fmt = new Intl.DateTimeFormat(DEFAULT_LOCALE, options);
		}
		dateFormatCache.set(cacheKey, fmt);
	}
	const date = value instanceof Date ? value : new Date(value);
	if (Number.isNaN(date.getTime())) return "";
	const rendered = fmt.format(date);
	return normalized === PSEUDO_LOCALE ? pseudoLocalize(rendered) : rendered;
}

export function formatNumber(
	locale: string,
	value: number,
	options: Intl.NumberFormatOptions = {},
): string {
	const normalized = normalizeLocaleTag(locale);
	const intlLocale = normalized === PSEUDO_LOCALE ? DEFAULT_LOCALE : normalized;
	const cacheKey = `${intlLocale}|${JSON.stringify(options)}`;
	let fmt = numberFormatCache.get(cacheKey);
	if (!fmt) {
		try {
			fmt = new Intl.NumberFormat(intlLocale, options);
		} catch {
			fmt = new Intl.NumberFormat(DEFAULT_LOCALE, options);
		}
		numberFormatCache.set(cacheKey, fmt);
	}
	return fmt.format(value);
}

export function formatKeyLabel(locale: string, chord: string): string {
	const normalized = normalizeLocaleTag(locale);
	const isPseudo = normalized === PSEUDO_LOCALE;
	const base = isPseudo ? DEFAULT_LOCALE : normalized;
	const table = KEY_LABELS[base] ?? KEY_LABELS[base.split("-")[0] ?? DEFAULT_LOCALE] ?? KEY_LABELS.en;
	const parts = chord
		.split("+")
		.map((part) => part.trim())
		.filter((part) => part.length > 0)
		.map((part) => table[part] ?? part);
	const joined = parts.join("+");
	return isPseudo ? pseudoLocalize(joined) : joined;
}
