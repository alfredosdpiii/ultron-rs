import { apiRequest, type ThingsSnapshot } from "../frame/model.ts";
import type { ProviderKindDescriptor, ProviderSnapshot } from "../providers/model.ts";
import { createSession, getSessionView, listSessions, type SessionRecord, submitSessionPrompt } from "../sessions/api.ts";
import { normalizeUserRole, type ServerFacts } from "./model.ts";

export type LoadedFirstRunData = {
	readonly things: ThingsSnapshot | null;
	readonly providers: ProviderSnapshot | null;
	readonly providerKinds: readonly ProviderKindDescriptor[];
	readonly sessions: readonly SessionRecord[];
	readonly facts: ServerFacts;
};

export async function loadFirstRunData(): Promise<LoadedFirstRunData> {
	const [thingsRes, provRes, kindsRes, sessions] = await Promise.all([
		apiRequest<ThingsSnapshot>("GET", "/_ultron-roam/things-admin/snapshot"),
		apiRequest<{ readonly snapshot: ProviderSnapshot }>("GET", "/_ultron-roam/providers/snapshot"),
		apiRequest<{ readonly kinds: readonly ProviderKindDescriptor[] }>("GET", "/_ultron-roam/providers/kinds"),
		listSessions().catch(() => [] as readonly SessionRecord[]),
	]);

	const things = thingsRes.ok ? thingsRes.data : null;
	const providers = provRes.ok ? provRes.data.snapshot : null;
	const providerKinds = kindsRes.ok ? kindsRes.data.kinds : [];

	const role = things ? normalizeUserRole(things.me.role) : "owner";
	const providerIds = providers
		? providers.accounts.filter((a) => a.status === "active").map((a) => a.accountId)
		: [];
	const projectIds = things
		? things.objects
				.filter((o) => !o.archived && (o.kind === "project" || o.kind === "pi.coding.project"))
				.map((o) => o.id)
		: [];
	const sessionIds = sessions.filter((s) => s.status === "active").map((s) => s.id);

	return {
		things,
		providers,
		providerKinds,
		sessions,
		facts: { role, providerIds, projectIds, sessionIds },
	};
}

export async function configureLocalProvider(input: {
	readonly accountId: string;
	readonly providerKind: string;
	readonly label: string;
	readonly apiKey: string;
	readonly endpointUrl?: string;
	readonly modelId?: string;
}): Promise<{ readonly ok: true; readonly accountId: string; readonly modelId: string } | { readonly ok: false; readonly message: string }> {
	const saveRes = await apiRequest("POST", "/_ultron-roam/providers/accounts/api-key", {
		accountId: input.accountId,
		providerKind: input.providerKind,
		label: input.label,
		apiKey: input.apiKey,
		endpointUrl: input.endpointUrl || undefined,
	});
	if (!saveRes.ok) {
		return { ok: false, message: saveRes.message };
	}
	const modelId = input.modelId ?? "fixture-model-a";
	const selRes = await apiRequest("POST", "/_ultron-roam/providers/select", {
		accountId: input.accountId,
		modelId,
	});
	if (!selRes.ok) {
		return { ok: false, message: selRes.message };
	}
	return { ok: true, accountId: input.accountId, modelId };
}

export async function createTourProjectOnServer(
	name: string,
	expectedAccessVersion: number,
): Promise<{ readonly ok: true; readonly id: string; readonly name: string } | { readonly ok: false; readonly message: string }> {
	const res = await apiRequest<{ readonly object?: { readonly id: string; readonly name: string }; readonly id?: string }>(
		"POST",
		"/_ultron-roam/things-admin/objects",
		{
			name: name.trim(),
			kind: "project",
			parentId: "root-workspace",
			isPrivate: false,
			expectedAccessVersion,
		},
	);
	if (!res.ok) {
		return { ok: false, message: res.message };
	}
	const createdId = res.data.object?.id ?? res.data.id ?? `proj-${Date.now()}`;
	const createdName = res.data.object?.name ?? name.trim();
	return { ok: true, id: createdId, name: createdName };
}

export async function ensureTourSession(
	existingSessionId: string | null,
	projectName: string,
	modelId: string | null,
): Promise<SessionRecord> {
	if (existingSessionId) {
		const view = await getSessionView(existingSessionId);
		return view.session;
	}
	return createSession({
		name: `${projectName} · First Session`,
		folderPath: `/workspace/${projectName.toLowerCase().replace(/[^a-z0-9-]+/g, "-") || "starter"}`,
		model: modelId ?? "fixture-model-a",
	});
}

export async function sendTourFirstMessage(
	sessionId: string,
	prompt: string,
	modelId: string | null,
	providerUrl?: string,
): Promise<string> {
	await submitSessionPrompt(sessionId, {
		prompt,
		submitId: `onboarding-first-${sessionId}`,
		model: modelId ?? "fixture-model-a",
		providerUrl: providerUrl || undefined,
	});

	for (let attempt = 0; attempt < 40; attempt += 1) {
		const view = await getSessionView(sessionId);
		const assistant = [...view.recentHistory.entries].reverse().find((e) => e.role !== "user" && e.role !== "system");
		if (assistant && assistant.content.trim().length > 0) {
			return assistant.content;
		}
		await new Promise<void>((resolve) => {
			setTimeout(resolve, 100);
		});
	}
	return "";
}
