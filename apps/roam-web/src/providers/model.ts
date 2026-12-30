export type SignInSource = "api-key" | "oauth-grant" | "env-or-cli";

export type ProviderKindDescriptor = {
	readonly kind: string;
	readonly apiId: string;
	readonly label: string;
	readonly defaultEndpoint: string;
	readonly supportedSignInSources: readonly SignInSource[];
	readonly loginCopy: string;
	readonly supportsCustomEndpoint: boolean;
};

export type ModelCapabilities = {
	readonly streaming: boolean;
	readonly toolUse: boolean;
	readonly vision: boolean;
	readonly reasoning: boolean;
	readonly thinkingLevels: readonly string[];
};

export type ModelCostInfo = {
	readonly inputPerMillionUsd: number;
	readonly outputPerMillionUsd: number;
	readonly cacheReadPerMillionUsd: number;
	readonly cacheWritePerMillionUsd: number;
	readonly currency: string;
};

export type ModelCatalogEntry = {
	readonly id: string;
	readonly providerKind: string;
	readonly displayName: string;
	readonly contextWindow: number;
	readonly maxOutputTokens: number;
	readonly cost: ModelCostInfo;
	readonly capabilities: ModelCapabilities;
	readonly endpointOverride?: string | null;
	readonly source: "builtin" | "models-json" | "custom";
};

export type UsageAccounting = {
	readonly promptTokens: number;
	readonly completionTokens: number;
	readonly totalTokens: number;
	readonly estimatedCostUsd: number;
	readonly turnCount: number;
};

export type ProviderAccountView = {
	readonly accountId: string;
	readonly personId: string;
	readonly providerKind: string;
	readonly label: string;
	readonly signInSource: SignInSource;
	readonly credentialRef: { readonly kind: string; readonly grantId?: string; readonly envVar?: string };
	readonly credentialEpoch: number;
	readonly status: "active" | "expired" | "revoked";
	readonly endpointUrl: string;
	readonly usage: UsageAccounting;
	readonly updatedAtMs: number;
};

export type SelectedModel = {
	readonly personId: string;
	readonly accountId: string;
	readonly modelId: string;
	readonly credentialEpoch: number;
	readonly selectedAtMs: number;
};

export type ProviderSnapshot = {
	readonly personId: string;
	readonly accounts: readonly ProviderAccountView[];
	readonly selected: SelectedModel | null;
	readonly modelsJsonGeneration: number;
	readonly modelsJsonEtag: string;
	readonly totalUsage: UsageAccounting;
};

export type CatalogPage = {
	readonly total: number;
	readonly offset: number;
	readonly limit: number;
	readonly entries: readonly ModelCatalogEntry[];
};

export type ModelWindow = {
	readonly items: readonly ModelCatalogEntry[];
	readonly start: number;
	readonly end: number;
	readonly total: number;
};

export function filterProviderModels(
	models: readonly ModelCatalogEntry[],
	query: string,
	providerFilter: string,
): readonly ModelCatalogEntry[] {
	const needle = query.trim().toLowerCase();
	const kindFilter = providerFilter.trim().toLowerCase();
	if (!needle && !kindFilter) return models;
	const out: ModelCatalogEntry[] = [];
	for (let i = 0; i < models.length; i++) {
		const m = models[i];
		if (!m) continue;
		if (kindFilter && m.providerKind.toLowerCase() !== kindFilter) continue;
		if (needle) {
			const hit =
				m.id.toLowerCase().includes(needle) ||
				m.displayName.toLowerCase().includes(needle) ||
				m.providerKind.toLowerCase().includes(needle);
			if (!hit) continue;
		}
		out.push(m);
	}
	return out;
}

export function windowProviderModels(
	models: readonly ModelCatalogEntry[],
	offset: number,
	pageSize = 30,
): ModelWindow {
	const total = models.length;
	const safeSize = Math.max(1, pageSize);
	const start = Math.max(0, Math.min(offset, Math.max(0, total - safeSize)));
	const end = Math.min(total, start + safeSize);
	return {
		items: models.slice(start, end),
		start,
		end,
		total,
	};
}

export function formatModelCost(cost: ModelCostInfo): string {
	if (cost.inputPerMillionUsd === 0 && cost.outputPerMillionUsd === 0) {
		return "Local / $0";
	}
	return `$${cost.inputPerMillionUsd.toFixed(2)} in / $${cost.outputPerMillionUsd.toFixed(2)} out per 1M`;
}

export function listCapabilityBadges(caps: ModelCapabilities): readonly string[] {
	const badges: string[] = [];
	if (caps.streaming) badges.push("streaming");
	if (caps.toolUse) badges.push("tools");
	if (caps.vision) badges.push("vision");
	if (caps.reasoning) badges.push("reasoning");
	return badges;
}
