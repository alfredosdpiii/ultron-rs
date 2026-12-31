import { type ApiResult, apiRequest, readStoredBearerToken } from "../frame/model.ts";
import type { CostConsent, ModelCallRecord, ModelCapability, ModelEndpointSpec } from "./model.ts";

export async function fetchEligibleModels(
	capability?: ModelCapability,
	includeDisabled = false,
): Promise<ApiResult<{ readonly models: readonly ModelEndpointSpec[] }>> {
	const qs = new URLSearchParams();
	if (capability) qs.set("capability", capability);
	if (includeDisabled) qs.set("includeDisabled", "true");
	const suffix = qs.toString() ? `?${qs.toString()}` : "";
	return apiRequest("GET", `/_ultron-roam/model-calls/models${suffix}`);
}

export async function fetchModelCallRecords(
	accountId?: string,
): Promise<ApiResult<{ readonly records: readonly ModelCallRecord[] }>> {
	const suffix = accountId ? `?accountId=${encodeURIComponent(accountId)}` : "";
	return apiRequest("GET", `/_ultron-roam/model-calls/records${suffix}`);
}

export async function invokeImageGenApi(payload: {
	readonly callId: string;
	readonly accountId: string;
	readonly modelId: string;
	readonly prompt: string;
	readonly aspectRatio?: string;
	readonly size?: string;
	readonly costConsent: CostConsent;
	readonly explicitRetry?: boolean;
}): Promise<ApiResult<{ readonly record: ModelCallRecord }>> {
	return apiRequest("POST", "/_ultron-roam/model-calls/image-gen", payload);
}

export async function invokeClassifyApi(payload: {
	readonly callId: string;
	readonly accountId: string;
	readonly modelId: string;
	readonly state: unknown;
	readonly questions: readonly {
		readonly id: string;
		readonly instructions: string;
		readonly allowedLabels: readonly string[];
	}[];
	readonly costConsent: CostConsent;
	readonly explicitRetry?: boolean;
}): Promise<ApiResult<{ readonly record: ModelCallRecord }>> {
	return apiRequest("POST", "/_ultron-roam/model-calls/classify", payload);
}

export async function cancelModelCallApi(
	callId: string,
	accountId?: string,
): Promise<ApiResult<{ readonly record: ModelCallRecord }>> {
	return apiRequest("POST", "/_ultron-roam/model-calls/cancel", { callId, accountId });
}

export async function fetchAuthenticatedBlob(urlPath: string): Promise<Blob | null> {
	const token = readStoredBearerToken();
	const headers: Record<string, string> = {};
	if (token) headers.Authorization = `Bearer ${token}`;
	const res = await fetch(urlPath, { headers, cache: "no-store" });
	if (!res.ok) return null;
	return res.blob();
}
