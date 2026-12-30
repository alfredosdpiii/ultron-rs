import { marked } from "marked";

export type CodeBlock = {
	readonly language: string;
	readonly code: string;
	readonly closed: boolean;
};

export type MarkdownBlock =
	| { readonly kind: "code"; readonly language: string; readonly code: string; readonly closed: boolean }
	| { readonly kind: "heading"; readonly depth: number; readonly text: string }
	| { readonly kind: "list"; readonly items: readonly string[] }
	| { readonly kind: "text"; readonly text: string };

function tokenToBlock(tok: { readonly type: string; readonly raw: string; readonly lang?: string; readonly text?: string; readonly depth?: number; readonly items?: readonly { readonly text: string }[] }, isLast: boolean, hasUnclosedFence: boolean): MarkdownBlock | null {
	switch (tok.type) {
		case "code":
			return { kind: "code", language: tok.lang || "text", code: tok.text ?? "", closed: !(isLast && hasUnclosedFence) };
		case "heading":
			return { kind: "heading", depth: tok.depth ?? 3, text: tok.text ?? "" };
		case "list":
			return { kind: "list", items: (tok.items ?? []).map((it) => it.text) };
		case "space":
			return null;
		default: {
			const text = (typeof tok.text === "string" ? tok.text : tok.raw).trim();
			return text ? { kind: "text", text } : null;
		}
	}
}

export function parseMarkdownBlocks(source: string): readonly MarkdownBlock[] {
	const { normalized, hasUnclosedFence } = closePartialMarkdown(source);
	const tokens = marked.lexer(normalized);
	const blocks: MarkdownBlock[] = [];
	for (let i = 0; i < tokens.length; i++) {
		const block = tokenToBlock(tokens[i], i === tokens.length - 1, hasUnclosedFence);
		if (block) blocks.push(block);
	}
	return blocks;
}

export type RenderedMarkdown = {
	readonly html: string;
	readonly codeBlocks: readonly CodeBlock[];
	readonly hasUnclosedFence: boolean;
};

const DANGEROUS_TAG_RE = /<(script|iframe|object|embed|style|link|meta|base|form)\b[^>]*>[\s\S]*?<\/\1>|<(script|iframe|object|embed|style|link|meta|base|form)\b[^>]*\/?>/gi;
const EVENT_HANDLER_RE = /\s+on[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi;
const DANGEROUS_URL_RE = /(href|src)\s*=\s*(["'])\s*(?:javascript|vbscript|data:text\/html):[^"']*\2/gi;

function escapeRawHtmlTags(source: string): string {
	const lines = source.split("\n");
	let inFence = false;
	const out: string[] = [];
	for (const line of lines) {
		if (/^\s*```/.test(line)) {
			inFence = !inFence;
			out.push(line);
			continue;
		}
		if (inFence) {
			out.push(line);
			continue;
		}
		out.push(line.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"));
	}
	return out.join("\n");
}

export function sanitizeHtml(html: string): string {
	return html
		.replace(DANGEROUS_TAG_RE, "")
		.replace(EVENT_HANDLER_RE, "")
		.replace(DANGEROUS_URL_RE, '$1=$2#$2');
}

export function extractCodeBlocks(source: string): { readonly blocks: readonly CodeBlock[]; readonly hasUnclosedFence: boolean } {
	const lines = source.split("\n");
	const blocks: CodeBlock[] = [];
	let openLang: string | null = null;
	let buf: string[] = [];
	for (const line of lines) {
		const fenceMatch = /^\s*```([a-zA-Z0-9_+-]*)\s*$/.exec(line);
		if (fenceMatch) {
			if (openLang === null) {
				openLang = fenceMatch[1] || "text";
				buf = [];
			} else {
				blocks.push({ language: openLang, code: buf.join("\n"), closed: true });
				openLang = null;
				buf = [];
			}
			continue;
		}
		if (openLang !== null) buf.push(line);
	}
	const hasUnclosedFence = openLang !== null;
	if (openLang !== null) {
		blocks.push({ language: openLang, code: buf.join("\n"), closed: false });
	}
	return { blocks, hasUnclosedFence };
}

export function closePartialMarkdown(source: string): { readonly normalized: string; readonly hasUnclosedFence: boolean } {
	const { hasUnclosedFence } = extractCodeBlocks(source);
	let normalized = source;
	if (hasUnclosedFence) {
		normalized = `${normalized}\n\`\`\``;
	}
	const backtickCount = (normalized.replace(/```[\s\S]*?```/g, "").match(/`/g) ?? []).length;
	if (backtickCount % 2 === 1) {
		normalized = `${normalized}\``;
	}
	return { normalized, hasUnclosedFence };
}

export function renderIncrementalMarkdown(source: string): RenderedMarkdown {
	const { blocks, hasUnclosedFence } = extractCodeBlocks(source);
	const { normalized } = closePartialMarkdown(source);
	const escaped = escapeRawHtmlTags(normalized);
	const rawHtml = marked.parse(escaped, { async: false, gfm: true, breaks: false });
	const html = sanitizeHtml(typeof rawHtml === "string" ? rawHtml : "");
	return { html, codeBlocks: blocks, hasUnclosedFence };
}
