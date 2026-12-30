export type HighlightTokenKind = "plain" | "keyword" | "string" | "comment" | "number" | "type";

export interface HighlightToken {
	readonly kind: HighlightTokenKind;
	readonly text: string;
}

export type SupportedLanguage = "ts" | "rust" | "python" | "json" | "text";

const KEYWORDS: Readonly<Record<SupportedLanguage, ReadonlySet<string> | null>> = {
	ts: new Set([
		"async", "await", "break", "case", "catch", "class", "const", "continue", "default", "else",
		"enum", "export", "extends", "false", "finally", "for", "from", "function", "if", "implements",
		"import", "in", "interface", "let", "new", "null", "of", "readonly", "return", "static",
		"switch", "throw", "true", "try", "type", "typeof", "undefined", "var", "void", "while",
	]),
	rust: new Set([
		"as", "async", "await", "break", "const", "continue", "crate", "else", "enum", "extern",
		"false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
		"pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
		"type", "unsafe", "use", "where", "while",
	]),
	python: new Set([
		"and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
		"else", "except", "False", "finally", "for", "from", "if", "import", "in", "is", "lambda",
		"None", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield",
	]),
	json: null,
	text: null,
};

export function detectLanguage(filePath: string): SupportedLanguage {
	const lower = filePath.toLowerCase();
	if (lower.endsWith(".ts") || lower.endsWith(".tsx") || lower.endsWith(".js") || lower.endsWith(".mjs")) return "ts";
	if (lower.endsWith(".rs")) return "rust";
	if (lower.endsWith(".py")) return "python";
	if (lower.endsWith(".json")) return "json";
	return "text";
}

export function classifyToken(word: string, lang: SupportedLanguage): HighlightTokenKind {
	if ((word.startsWith("//") && lang !== "python") || (word.startsWith("#") && lang === "python")) return "comment";
	if (word.startsWith('"') || word.startsWith("'") || word.startsWith("`")) return "string";
	if (/^\d/.test(word)) return "number";
	if (KEYWORDS[lang]?.has(word)) return "keyword";
	if (/^[A-Z][A-Za-z0-9_]*$/.test(word)) return "type";
	return "plain";
}

const TOKEN_RE = /(\/\/.*$|#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/g;

export function highlightLine(content: string, lang: SupportedLanguage): HighlightToken[] {
	if (lang === "text" || content.length === 0) return [{ kind: "plain", text: content }];
	const tokens: HighlightToken[] = [];
	let cursor = 0;
	TOKEN_RE.lastIndex = 0;
	for (let m = TOKEN_RE.exec(content); m !== null; m = TOKEN_RE.exec(content)) {
		if (m.index > cursor) tokens.push({ kind: "plain", text: content.slice(cursor, m.index) });
		const word = m[0] ?? "";
		tokens.push({ kind: classifyToken(word, lang), text: word });
		cursor = m.index + word.length;
	}
	if (cursor < content.length) tokens.push({ kind: "plain", text: content.slice(cursor) });
	return tokens;
}
