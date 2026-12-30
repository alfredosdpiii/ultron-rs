import { marked, type Token, type Tokens } from "marked";

export type SafeMdNode =
	| { readonly kind: "heading"; readonly depth: 1 | 2 | 3 | 4 | 5 | 6; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "paragraph"; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "blockquote"; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "list"; readonly ordered: boolean; readonly items: readonly (readonly SafeMdNode[])[] }
	| { readonly kind: "code"; readonly lang: string; readonly text: string }
	| { readonly kind: "codespan"; readonly text: string }
	| { readonly kind: "strong"; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "em"; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "del"; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "link"; readonly href: string; readonly title: string; readonly children: readonly SafeMdNode[] }
	| { readonly kind: "hr" }
	| { readonly kind: "br" }
	| { readonly kind: "text"; readonly text: string };

const SAFE_URL_SCHEME = /^(?:https?|mailto):/i;
const CONTROL_AND_SPACE = /[\u0000-\u0020\u007f-\u009f]+/g;

export function sanitizeUrl(raw: string | null | undefined): string | null {
	if (!raw) return null;
	const trimmed = raw.trim();
	if (trimmed.length === 0) return null;
	const normalized = trimmed.replace(CONTROL_AND_SPACE, "");
	if (normalized.startsWith("//")) return null;
	if (normalized.startsWith("#") || normalized.startsWith("/") || normalized.startsWith("./") || normalized.startsWith("../")) {
		return trimmed;
	}
	const colonIdx = normalized.indexOf(":");
	const slashIdx = normalized.indexOf("/");
	if (colonIdx !== -1 && (slashIdx === -1 || colonIdx < slashIdx)) {
		return SAFE_URL_SCHEME.test(normalized) ? trimmed : null;
	}
	return trimmed;
}

function convertLinkToken(link: Tokens.Link): SafeMdNode {
	const safeHref = sanitizeUrl(link.href);
	const children = convertInlineTokens(link.tokens);
	if (safeHref) {
		return { kind: "link", href: safeHref, title: link.title ?? "", children };
	}
	return { kind: "text", text: `[blocked-link: ${link.text || link.raw}]` };
}

const INLINE_HANDLERS: Readonly<Record<string, (token: Token) => SafeMdNode[]>> = {
	text: (token) => {
		const t = token as Tokens.Text;
		return t.tokens && t.tokens.length > 0 ? convertInlineTokens(t.tokens) : [{ kind: "text", text: t.text }];
	},
	escape: (token) => [{ kind: "text", text: (token as Tokens.Escape).text }],
	codespan: (token) => [{ kind: "codespan", text: (token as Tokens.Codespan).text }],
	strong: (token) => [{ kind: "strong", children: convertInlineTokens((token as Tokens.Strong).tokens) }],
	em: (token) => [{ kind: "em", children: convertInlineTokens((token as Tokens.Em).tokens) }],
	del: (token) => [{ kind: "del", children: convertInlineTokens((token as Tokens.Del).tokens) }],
	br: () => [{ kind: "br" }],
	link: (token) => [convertLinkToken(token as Tokens.Link)],
	image: (token) => [{ kind: "text", text: (token as Tokens.Image).text || "[image]" }],
	html: (token) => [{ kind: "text", text: token.raw }],
};

function convertInlineTokens(tokens: readonly Token[] | undefined): SafeMdNode[] {
	if (!tokens || tokens.length === 0) return [];
	const out: SafeMdNode[] = [];
	for (const token of tokens) {
		const handler = INLINE_HANDLERS[token.type];
		if (handler) {
			out.push(...handler(token));
		} else if ("raw" in token && typeof token.raw === "string" && token.raw.length > 0) {
			out.push({ kind: "text", text: token.raw });
		}
	}
	return out;
}

const BLOCK_HANDLERS: Readonly<Record<string, (token: Token) => SafeMdNode | null>> = {
	space: () => null,
	heading: (token) => {
		const h = token as Tokens.Heading;
		const depth = Math.min(6, Math.max(1, h.depth)) as 1 | 2 | 3 | 4 | 5 | 6;
		return { kind: "heading", depth, children: convertInlineTokens(h.tokens) };
	},
	paragraph: (token) => ({
		kind: "paragraph",
		children: convertInlineTokens((token as Tokens.Paragraph).tokens),
	}),
	text: (token) => {
		const t = token as Tokens.Text;
		const children = t.tokens ? convertInlineTokens(t.tokens) : [{ kind: "text" as const, text: t.text }];
		return { kind: "paragraph", children };
	},
	blockquote: (token) => ({
		kind: "blockquote",
		children: convertBlockTokens((token as Tokens.Blockquote).tokens),
	}),
	list: (token) => {
		const list = token as Tokens.List;
		return { kind: "list", ordered: Boolean(list.ordered), items: list.items.map((item) => convertBlockTokens(item.tokens)) };
	},
	code: (token) => {
		const c = token as Tokens.Code;
		return { kind: "code", lang: c.lang ?? "", text: c.text };
	},
	hr: () => ({ kind: "hr" }),
	html: (token) => ({ kind: "paragraph", children: [{ kind: "text", text: token.raw }] }),
};

function convertBlockTokens(tokens: readonly Token[]): SafeMdNode[] {
	const out: SafeMdNode[] = [];
	for (const token of tokens) {
		const handler = BLOCK_HANDLERS[token.type];
		if (handler) {
			const node = handler(token);
			if (node) out.push(node);
		} else if ("raw" in token && typeof token.raw === "string" && token.raw.trim().length > 0) {
			out.push({ kind: "paragraph", children: [{ kind: "text", text: token.raw }] });
		}
	}
	return out;
}

export function renderSafeMarkdownToNodes(markdown: string): readonly SafeMdNode[] {
	if (markdown.length === 0) return [];
	const tokens = marked.lexer(markdown, { gfm: true, breaks: false });
	return convertBlockTokens(tokens);
}

function verifySingleNode(node: SafeMdNode): boolean {
	if (node.kind === "link") {
		return sanitizeUrl(node.href) !== null && verifySafeNodesInvariant(node.children);
	}
	if (node.kind === "list") {
		return node.items.every((item) => verifySafeNodesInvariant(item));
	}
	if ("children" in node) {
		return verifySafeNodesInvariant(node.children);
	}
	return true;
}

export function verifySafeNodesInvariant(nodes: readonly SafeMdNode[]): boolean {
	return nodes.every(verifySingleNode);
}
