export type MentionKind = "person" | "agent" | "thing" | "path" | `plugin:${string}`;

export type MentionRef = {
	readonly kind: MentionKind;
	readonly targetId: string;
	readonly displayLabel: string;
};

export type MentionCandidate = {
	readonly kind: MentionKind;
	readonly targetId: string;
	readonly displayLabel: string;
	readonly secondaryLabel?: string | null;
	readonly workspaceHint?: string | null;
	readonly openable: boolean;
	readonly token: string;
};

export type MentionLookupPage = {
	readonly requestSeq: number;
	readonly total: number;
	readonly offset: number;
	readonly limit: number;
	readonly hasMore: boolean;
	readonly items: readonly MentionCandidate[];
};

export type ResolvedTraceEntry = {
	readonly index: number;
	readonly kind: MentionKind;
	readonly targetId: string;
	readonly displayLabel: string;
	readonly status: "expanded" | "refused" | "over_limit";
	readonly code?: string | null;
	readonly reason?: string | null;
	readonly bytesUsed: number;
};

export type ExpandOutcome = {
	readonly promptText: string;
	readonly renderedXml: string;
	readonly refusals: readonly ResolvedTraceEntry[];
	readonly trace: readonly ResolvedTraceEntry[];
	readonly totalBytes: number;
	readonly totalTokens: number;
	readonly refusedCount: number;
};

export const TOKEN_PREFIX = "@[[m1:";
export const TOKEN_SUFFIX = "]]";

const BIDI_RE = /[\u202A-\u202E\u2066-\u2069\u200E\u200F]/g;
const CTRL_RE = /[\u0000-\u001F\u007F]/g;

export function sanitizeDisplayLabel(raw: string): string {
	const cleaned = raw
		.replace(BIDI_RE, "")
		.replace(/[\r\n\t]+/g, " ")
		.replace(CTRL_RE, "")
		.replace(/\s+/g, " ")
		.trim()
		.slice(0, 160);
	return cleaned.length > 0 ? cleaned : "unnamed";
}

function bytesToBase64Url(bytes: Uint8Array): string {
	let binary = "";
	for (let i = 0; i < bytes.length; i += 1) {
		binary += String.fromCharCode(bytes[i] ?? 0);
	}
	return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function base64UrlToBytes(encoded: string): Uint8Array {
	const normalized = encoded.replace(/-/g, "+").replace(/_/g, "/");
	const padLen = (4 - (normalized.length % 4)) % 4;
	const binary = atob(normalized + "=".repeat(padLen));
	const out = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i += 1) {
		out[i] = binary.charCodeAt(i);
	}
	return out;
}

export function encodeMentionToken(ref: MentionRef): string {
	const payload = JSON.stringify({
		k: ref.kind,
		i: ref.targetId.trim(),
		l: sanitizeDisplayLabel(ref.displayLabel),
	});
	const encoded = bytesToBase64Url(new TextEncoder().encode(payload));
	return `${TOKEN_PREFIX}${encoded}${TOKEN_SUFFIX}`;
}

export function decodeMentionToken(token: string): MentionRef | null {
	if (!token.startsWith(TOKEN_PREFIX) || !token.endsWith(TOKEN_SUFFIX)) return null;
	const body = token.slice(TOKEN_PREFIX.length, token.length - TOKEN_SUFFIX.length);
	try {
		const raw = new TextDecoder().decode(base64UrlToBytes(body));
		const parsed = JSON.parse(raw) as Partial<{ k: string; i: string; l: string }>;
		if (typeof parsed.k !== "string" || typeof parsed.i !== "string" || typeof parsed.l !== "string") {
			return null;
		}
		const targetId = parsed.i.trim();
		if (!targetId) return null;
		return {
			kind: parsed.k as MentionKind,
			targetId,
			displayLabel: sanitizeDisplayLabel(parsed.l),
		};
	} catch {
		return null;
	}
}

export function extractMentionTokens(draft: string): { readonly rendered: string; readonly mentions: readonly MentionRef[] } {
	const mentions: MentionRef[] = [];
	let rendered = "";
	let cursor = 0;

	while (cursor < draft.length) {
		const start = draft.indexOf(TOKEN_PREFIX, cursor);
		if (start === -1) {
			rendered += draft.slice(cursor);
			break;
		}
		rendered += draft.slice(cursor, start);
		const afterPrefix = start + TOKEN_PREFIX.length;
		const endIdx = draft.indexOf(TOKEN_SUFFIX, afterPrefix);
		if (endIdx !== -1) {
			const end = endIdx + TOKEN_SUFFIX.length;
			const decoded = decodeMentionToken(draft.slice(start, end));
			if (decoded) {
				mentions.push(decoded);
				rendered += `@${decoded.displayLabel}`;
				cursor = end;
				continue;
			}
		}
		rendered += TOKEN_PREFIX;
		cursor = afterPrefix;
	}

	return { rendered, mentions };
}

export type ActiveTrigger = {
	readonly start: number;
	readonly end: number;
	readonly query: string;
};

export function detectMentionTrigger(text: string, cursorPos: number): ActiveTrigger | null {
	const clamped = Math.max(0, Math.min(cursorPos, text.length));
	const before = text.slice(0, clamped);
	const atIdx = before.lastIndexOf("@");
	if (atIdx === -1) return null;
	if (atIdx > 0 && !/\s/.test(before[atIdx - 1] ?? "")) return null;
	const fragment = before.slice(atIdx + 1);
	if (fragment.startsWith("[[") || /\n/.test(fragment)) return null;
	return { start: atIdx, end: clamped, query: fragment };
}

export function insertTokenAtTrigger(
	text: string,
	trigger: ActiveTrigger,
	token: string,
): { readonly nextText: string; readonly nextCursor: number } {
	const prefix = text.slice(0, trigger.start);
	const suffix = text.slice(trigger.end);
	const spacer = suffix.startsWith(" ") ? "" : " ";
	const inserted = `${token}${spacer}`;
	return {
		nextText: `${prefix}${inserted}${suffix}`,
		nextCursor: prefix.length + inserted.length,
	};
}

export class StaleCompletionGuard {
	#nextSeq = 0;
	#appliedSeq = 0;

	nextSeq(): number {
		this.#nextSeq += 1;
		return this.#nextSeq;
	}

	accept(seq: number): boolean {
		if (seq < this.#appliedSeq) return false;
		this.#appliedSeq = seq;
		return true;
	}

	get appliedSeq(): number {
		return this.#appliedSeq;
	}

	get latestSeq(): number {
		return this.#nextSeq;
	}
}
