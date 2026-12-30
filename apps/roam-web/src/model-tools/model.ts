export type ModelCapability = "image_gen" | "classify";

export type ModelEndpointSpec = {
	readonly modelId: string;
	readonly providerId: string;
	readonly displayName: string;
	readonly capabilities: readonly ModelCapability[];
	readonly endpointUrl?: string;
	readonly enabled: boolean;
	readonly estimatedCostUsdMicros: number;
	readonly maxImageBytes: number;
	readonly allowedImageMimes: readonly string[];
};

export type CostConsent = {
	readonly accepted: boolean;
	readonly maxCostUsdMicros?: number;
	readonly acceptedBy?: string;
};

export type ImageBlobRef = {
	readonly sha256: string;
	readonly mimeType: string;
	readonly byteLen: number;
	readonly urlPath: string;
};

export type ClassificationAnswer = {
	readonly questionId: string;
	readonly label: string;
	readonly confidence: number;
	readonly probabilities?: Readonly<Record<string, number>>;
};

export type ModelCallUsage = {
	readonly inputTokens: number;
	readonly outputTokens: number;
	readonly costUsdMicros: number;
	readonly latencyMs: number;
};

export type ModelCallOutcome =
	| {
			readonly kind: "image_gen";
			readonly images: readonly ImageBlobRef[];
			readonly revisedPrompt?: string;
	  }
	| {
			readonly kind: "classify";
			readonly answers: readonly ClassificationAnswer[];
	  };

export type ModelCallStatus = "pending" | "running" | "completed" | "failed" | "cancelled";

export type ModelCallRecord = {
	readonly callId: string;
	readonly accountId: string;
	readonly modelId: string;
	readonly capability: ModelCapability;
	readonly status: ModelCallStatus;
	readonly dispatchCount: number;
	readonly costConsent: CostConsent;
	readonly outcome?: ModelCallOutcome;
	readonly usage?: ModelCallUsage;
	readonly errorCode?: string;
	readonly errorMessage?: string;
	readonly createdAtMs: number;
	readonly updatedAtMs: number;
};

export function filterModelsByCapability(
	models: readonly ModelEndpointSpec[],
	capability: ModelCapability,
): readonly ModelEndpointSpec[] {
	return models.filter((m) => m.enabled && m.capabilities.includes(capability));
}

export function formatCostUsd(micros: number): string {
	const usd = micros / 1_000_000;
	if (usd < 0.01) return `$${usd.toFixed(4)}`;
	return `$${usd.toFixed(2)}`;
}

export function hasValidCostConsent(model: ModelEndpointSpec | undefined, consent: CostConsent): boolean {
	if (!model || !consent.accepted) return false;
	if (consent.maxCostUsdMicros !== undefined && model.estimatedCostUsdMicros > consent.maxCostUsdMicros) {
		return false;
	}
	return true;
}
