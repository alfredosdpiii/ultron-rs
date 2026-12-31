import { type ApiResult, apiRequest } from "../frame/model.ts";
import type { ChildHandle, ChildResultRef, ChildState, ChildrenStatusView } from "./model.ts";

export type StartSubagentInput = {
	readonly parentSessionId: string;
	readonly name: string;
	readonly task: string;
	readonly parentGrants?: readonly string[];
	readonly scopeGrants?: readonly string[];
	readonly leaseEpoch?: number;
	readonly timeoutMs?: number;
	readonly forkedFromEntryId?: string;
};

type StartResponse = { readonly ok: boolean; readonly child: ChildHandle };
type ListResponse = { readonly ok: boolean; readonly children: readonly ChildHandle[] };
type StatusResponse = { readonly ok: boolean; readonly status: ChildrenStatusView };
type CancelResponse = {
	readonly ok: boolean;
	readonly cancel: {
		readonly childId: string;
		readonly state: ChildState;
		readonly cancelledIds: readonly string[];
		readonly alreadyTerminal: boolean;
	};
};
type CancelParentResponse = {
	readonly ok: boolean;
	readonly cancelParent: {
		readonly parentSessionId: string;
		readonly cancelledIds: readonly string[];
		readonly remainingRunning: number;
	};
};
type CollectResponse = {
	readonly ok: boolean;
	readonly collect: {
		readonly childId: string;
		readonly state: ChildState;
		readonly resultRef: ChildResultRef;
		readonly collectCount: number;
		readonly idempotentReplay: boolean;
	};
};

export async function startSubagent(input: StartSubagentInput): Promise<ApiResult<ChildHandle>> {
	const res = await apiRequest<StartResponse>("POST", "/_ultron-roam/children/start", input);
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.child };
}

export async function listSubagents(parentSessionId?: string): Promise<ApiResult<readonly ChildHandle[]>> {
	const query = parentSessionId ? `?parentSessionId=${encodeURIComponent(parentSessionId)}` : "";
	const res = await apiRequest<ListResponse>("GET", `/_ultron-roam/children/list${query}`);
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.children };
}

export async function getSubagentsStatus(): Promise<ApiResult<ChildrenStatusView>> {
	const res = await apiRequest<StatusResponse>("GET", "/_ultron-roam/children/status");
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.status };
}

export async function cancelSubagent(childId: string, reason?: string): Promise<ApiResult<CancelResponse["cancel"]>> {
	const res = await apiRequest<CancelResponse>("POST", "/_ultron-roam/children/cancel", { childId, reason });
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.cancel };
}

export async function cancelParentSubagents(
	parentSessionId: string,
	reason?: string,
): Promise<ApiResult<CancelParentResponse["cancelParent"]>> {
	const res = await apiRequest<CancelParentResponse>("POST", "/_ultron-roam/children/cancel-parent", {
		parentSessionId,
		reason,
	});
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.cancelParent };
}

export async function collectSubagent(childId: string): Promise<ApiResult<CollectResponse["collect"]>> {
	const res = await apiRequest<CollectResponse>("POST", "/_ultron-roam/children/collect", { childId });
	if (!res.ok) return res;
	return { ok: true, status: res.status, data: res.data.collect };
}
