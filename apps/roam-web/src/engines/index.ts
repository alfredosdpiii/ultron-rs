import type { CodeToken, DiagramEngine, DiagramRenderResult, PageEngines } from "@ultron/roam/v1/web";
import { marked } from "marked";

export class PatternCache extends Map<string, RegExp> {
	readonly limit: number;

	constructor(limit = 1024) {
		super();
		this.limit = limit;
	}

	override get(pattern: string): RegExp | undefined {
		const hit = super.get(pattern);
		if (hit !== undefined) {
			super.delete(pattern);
			super.set(pattern, hit);
		}
		return hit;
	}

	override set(pattern: string, compiled: RegExp): this {
		super.delete(pattern);
		super.set(pattern, compiled);
		for (const oldest of this.keys()) {
			if (this.size <= this.limit) break;
			super.delete(oldest);
		}
		return this;
	}
}

const KEYWORDS: Readonly<Record<string, ReadonlySet<string>>> = {
	ts: new Set(["const", "let", "function", "return", "type", "import", "export", "async", "await", "if", "else"]),
	typescript: new Set(["const", "let", "function", "return", "type", "import", "export", "async", "await", "if", "else"]),
	js: new Set(["const", "let", "function", "return", "import", "export", "async", "await", "if", "else"]),
	rust: new Set(["fn", "let", "mut", "pub", "struct", "enum", "impl", "match", "async", "await", "return", "use"]),
	rs: new Set(["fn", "let", "mut", "pub", "struct", "enum", "impl", "match", "async", "await", "return", "use"]),
	json: new Set(["true", "false", "null"]),
};

const WORD_OR_SYMBOL = /\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b|"[^"]*"|'[^']*'|\/\/.*$/g;

export type PeleLoader = () => Promise<{ readonly renderSvg: (source: string) => string | Promise<string> }>;

export type EngineOptions = {
	readonly loadPele?: PeleLoader;
	readonly patternLimit?: number;
	readonly onEngineError?: (error: Error) => void;
};

function escapeXml(raw: string): string {
	return raw
		.replaceAll("&", "&amp;")
		.replaceAll("<", "&lt;")
		.replaceAll(">", "&gt;")
		.replaceAll('"', "&quot;");
}

function renderFallbackDiagramSvg(source: string): string {
	const lines = source.trim().split(/\r?\n/).slice(0, 8);
	const height = Math.max(64, 28 + lines.length * 20);
	const textNodes = lines
		.map((line, idx) => `<text x="16" y="${32 + idx * 20}" font-family="monospace" font-size="12">${escapeXml(line)}</text>`)
		.join("");
	return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 420 ${height}" role="img" aria-label="Diagram">${textNodes}</svg>`;
}

function classifyToken(text: string, keywords: ReadonlySet<string>): CodeToken {
	if (text.startsWith("//")) return { text, kind: "comment" };
	if (text.startsWith('"') || text.startsWith("'")) return { text, kind: "string" };
	if (/^\d/.test(text)) return { text, kind: "number" };
	if (keywords.has(text)) return { text, kind: "keyword" };
	return { text, kind: "plain" };
}

function tokenizeLineWithCache(line: string, lang: string, patterns: PatternCache): readonly CodeToken[] {
	const keywords = KEYWORDS[lang.toLowerCase()];
	if (!keywords) return [{ text: line, kind: "plain" }];
	const re = patterns.get(lang) ?? new RegExp(WORD_OR_SYMBOL.source, "g");
	patterns.set(lang, re);
	re.lastIndex = 0;
	const tokens: CodeToken[] = [];
	let cursor = 0;
	for (const match of line.matchAll(re)) {
		const idx = match.index ?? cursor;
		if (idx > cursor) tokens.push({ text: line.slice(cursor, idx), kind: "plain" });
		tokens.push(classifyToken(match[0], keywords));
		cursor = idx + match[0].length;
	}
	if (cursor < line.length) tokens.push({ text: line.slice(cursor), kind: "plain" });
	return tokens;
}

function createDiagramEngine(loadPele?: PeleLoader, onEngineError?: (error: Error) => void): DiagramEngine {
	let pending: Promise<{ readonly renderSvg: (source: string) => string | Promise<string> }> | undefined;
	const resolvePele = async () => {
		if (!loadPele) return null;
		if (!pending) {
			pending = loadPele().catch((err) => {
				pending = undefined;
				throw err;
			});
		}
		return pending;
	};
	return {
		render: async (source: string): Promise<DiagramRenderResult> => {
			try {
				const pele = await resolvePele();
				if (pele) return { svg: await pele.renderSvg(source), engine: "pele", degraded: false };
			} catch (err) {
				const error = err instanceof Error ? err : new Error(String(err));
				onEngineError?.(error);
				return { svg: renderFallbackDiagramSvg(source), engine: "fallback", degraded: true };
			}
			return { svg: renderFallbackDiagramSvg(source), engine: "fallback", degraded: true };
		},
	};
}

export function createPageEngines(options: EngineOptions = {}): PageEngines {
	const patterns = new PatternCache(options.patternLimit ?? 1024);
	return {
		markdown: {
			renderHtml: async (markdown: string): Promise<string> => marked.parse(markdown, { async: true, gfm: true }),
		},
		code: {
			hasLanguage: (language: string): boolean => Object.prototype.hasOwnProperty.call(KEYWORDS, language.toLowerCase()),
			tokenize: async (source: string, language: string): Promise<readonly (readonly CodeToken[])[]> =>
				source.split(/\r?\n/).map((line) => tokenizeLineWithCache(line, language, patterns)),
		},
		diagrams: createDiagramEngine(options.loadPele, options.onEngineError),
	};
}
