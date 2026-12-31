import type { FileScope } from "../files/api.ts";
import type { ExpandOutcome, MentionKind, MentionLookupPage, MentionRef } from "./tokens.ts";

function scopeHeaders(scope: FileScope): Record<string, string> {
	return {
		"X-Roam-Machine-Id": scope.machineId,
		"X-Roam-Sign-In": scope.signInId,
		"X-Roam-Work-Lease": scope.workLeaseId,
	};
}

export async function lookupMentions(
	scope: FileScope,
	params: {
		readonly query: string;
		readonly kind?: MentionKind;
		readonly offset?: number;
		readonly limit?: number;
		readonly seq: number;
	},
	signal?: AbortSignal,
): Promise<MentionLookupPage> {
	const qs = new URLSearchParams();
	qs.set("q", params.query);
	if (params.kind) qs.set("kind", params.kind);
	if (params.offset !== undefined) qs.set("offset", String(params.offset));
	if (params.limit !== undefined) qs.set("limit", String(params.limit));
	qs.set("seq", String(params.seq));

	const res = await fetch(`/_ultron-roam/mentions/lookup?${qs.toString()}`, {
		headers: scopeHeaders(scope),
		cache: "no-store",
		signal,
	});
	if (!res.ok) {
		throw new Error(`Mention lookup failed (${res.status})`);
	}
	return (await res.json()) as MentionLookupPage;
}

export async function resolveMentions(
	scope: FileScope,
	draft: string,
	mentions: readonly MentionRef[] = [],
): Promise<ExpandOutcome> {
	const res = await fetch("/_ultron-roam/mentions/resolve", {
		method: "POST",
		headers: {
			...scopeHeaders(scope),
			"Content-Type": "application/json",
		},
		body: JSON.stringify({ draft, mentions }),
		cache: "no-store",
	});
	if (!res.ok) {
		throw new Error(`Mention resolve failed (${res.status})`);
	}
	return (await res.json()) as ExpandOutcome;
}
