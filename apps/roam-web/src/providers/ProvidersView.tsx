import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { apiRequest } from "../frame/model.ts";
import { focusRouteHeading } from "../router/index.ts";
import { AccountFormCard } from "./AccountFormCard.tsx";
import { ModelPickerCard } from "./ModelPickerCard.tsx";
import type {
	CatalogPage,
	ModelCatalogEntry,
	ProviderAccountView,
	ProviderKindDescriptor,
	ProviderSnapshot,
} from "./model.ts";

type ProvidersPageState = {
	readonly kinds: readonly ProviderKindDescriptor[];
	readonly snapshot: ProviderSnapshot | null;
	readonly catalog: readonly ModelCatalogEntry[];
	readonly pickerError: string | null;
	readonly turnStatus: string | null;
};

const INITIAL_STATE: ProvidersPageState = {
	kinds: [],
	snapshot: null,
	catalog: [],
	pickerError: null,
	turnStatus: null,
};

function parseSeedCount(search: string): number {
	const raw = new URLSearchParams(search).get("seedCount");
	const parsed = raw ? Number.parseInt(raw, 10) : 0;
	return Number.isFinite(parsed) && parsed > 0 ? Math.min(parsed, 2000) : 0;
}

function resolveDefaultAccountId(snapshot: ProviderSnapshot | null): string {
	if (snapshot?.selected) return snapshot.selected.accountId;
	const active = snapshot?.accounts.find((a) => a.status === "active");
	if (active) return active.accountId;
	const first = snapshot?.accounts[0];
	return first ? first.accountId : "local-stream";
}

async function fetchProvidersBundle(seedCount?: number): Promise<Partial<ProvidersPageState>> {
	const count = seedCount ?? parseSeedCount(globalThis.location ? globalThis.location.search : "");
	const catalogPath = count > 0 ? `/_ultron-roam/providers/catalog?seedCount=${count}` : "/_ultron-roam/providers/catalog";
	const [kindsRes, snapRes, catRes] = await Promise.all([
		apiRequest<{ readonly kinds: readonly ProviderKindDescriptor[] }>("GET", "/_ultron-roam/providers/kinds"),
		apiRequest<{ readonly snapshot: ProviderSnapshot }>("GET", "/_ultron-roam/providers/snapshot"),
		apiRequest<{ readonly catalog: CatalogPage }>("GET", catalogPath),
	]);
	performance.mark("roam:providers:ready");
	return {
		...(kindsRes.ok ? { kinds: kindsRes.data.kinds } : {}),
		...(snapRes.ok ? { snapshot: snapRes.data.snapshot } : { pickerError: snapRes.message }),
		...(catRes.ok ? { catalog: catRes.data.catalog.entries } : { pickerError: catRes.message }),
	};
}

function AccountRow({
	acct,
	onRefresh,
	onRevoke,
}: {
	readonly acct: ProviderAccountView;
	readonly onRefresh: (accountId: string) => Promise<void>;
	readonly onRevoke: (accountId: string) => Promise<void>;
}): ReactNode {
	return (
		<div
			className="roam-actions"
			data-testid="provider-account-row"
			data-account-id={acct.accountId}
			data-account-status={acct.status}
		>
			<span>
				<strong>{acct.label}</strong> ({acct.accountId} · {acct.providerKind} · {acct.status} · epoch{" "}
				{acct.credentialEpoch} · ref: {acct.credentialRef.kind})
			</span>
			{acct.signInSource === "oauth-grant" ? (
				<Button
					className="roam-btn"
					data-testid={`provider-refresh-btn-${acct.accountId}`}
					onClick={() => void onRefresh(acct.accountId)}
				>
					Refresh
				</Button>
			) : null}
			<Button
				className="roam-btn"
				data-testid={`provider-revoke-btn-${acct.accountId}`}
				onClick={() => void onRevoke(acct.accountId)}
			>
				Revoke
			</Button>
		</div>
	);
}

export function ProvidersView(): ReactNode {
	const [page, setPage] = useState<ProvidersPageState>(INITIAL_STATE);

	const loadAll = async (seedCount?: number): Promise<void> => {
		const next = await fetchProvidersBundle(seedCount);
		setPage((prev) => ({ ...prev, ...next }));
	};

	useMountEffect(() => {
		focusRouteHeading();
		void loadAll();
	});

	const postAndReload = async (path: string, body: Record<string, unknown>): Promise<void> => {
		setPage((prev) => ({ ...prev, pickerError: null }));
		const res = await apiRequest("POST", path, body);
		if (!res.ok) {
			setPage((prev) => ({ ...prev, pickerError: res.message }));
			return;
		}
		await loadAll();
	};

	const handleRunTurn = async (): Promise<void> => {
		setPage((prev) => ({ ...prev, pickerError: null, turnStatus: null }));
		const res = await apiRequest<{ readonly provenance?: { readonly model?: string } }>(
			"POST",
			"/_ultron-roam/harness/turn",
			{ sessionId: "live-providers-e2e", useSelectedProvider: true, prompt: "provider verification turn" },
		);
		if (!res.ok) {
			setPage((prev) => ({ ...prev, pickerError: `${res.error}: ${res.message}` }));
			return;
		}
		setPage((prev) => ({
			...prev,
			turnStatus: `Turn succeeded with ${res.data.provenance?.model ?? "selected model"}`,
		}));
		await loadAll();
	};

	const activeAccountId = resolveDefaultAccountId(page.snapshot);

	return (
		<section className="roam-card" data-testid="providers-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Model Providers &amp; Authentication
			</h1>

			{page.pickerError ? (
				<div className="roam-error-card" role="alert" data-testid="provider-picker-error">
					{page.pickerError}
				</div>
			) : null}

			{page.turnStatus ? (
				<div className="roam-card" data-testid="provider-turn-result">
					{page.turnStatus}
				</div>
			) : null}

			<div className="roam-card" data-testid="provider-active-selection">
				<strong>Active selection:</strong>{" "}
				{page.snapshot?.selected
					? `${page.snapshot.selected.accountId} / ${page.snapshot.selected.modelId} (epoch ${page.snapshot.selected.credentialEpoch})`
					: "None"}
				{" · "}
				<span>
					Usage: {page.snapshot?.totalUsage.totalTokens ?? 0} tokens ($
					{(page.snapshot?.totalUsage.estimatedCostUsd ?? 0).toFixed(4)})
				</span>
				<div className="roam-actions">
					<Button className="roam-btn" data-testid="provider-run-turn-btn" onClick={() => void handleRunTurn()}>
						Run Turn with Selected Model
					</Button>
					<Button className="roam-btn" data-testid="provider-load-1000-btn" onClick={() => void loadAll(1000)}>
						Load 1000-Entry Catalog
					</Button>
				</div>
			</div>

			<AccountFormCard
				kinds={page.kinds}
				onSaved={() => loadAll()}
				onError={(msg) => setPage((prev) => ({ ...prev, pickerError: msg }))}
			/>

			<div className="roam-card" data-testid="provider-accounts-list">
				<h2>Configured Accounts ({page.snapshot?.accounts.length ?? 0})</h2>
				{(page.snapshot?.accounts ?? []).map((acct) => (
					<AccountRow
						key={acct.accountId}
						acct={acct}
						onRefresh={(id) => postAndReload("/_ultron-roam/providers/accounts/refresh", { accountId: id })}
						onRevoke={(id) => postAndReload("/_ultron-roam/providers/accounts/revoke", { accountId: id })}
					/>
				))}
			</div>

			<ModelPickerCard
				kinds={page.kinds}
				catalog={page.catalog}
				selectedModelId={page.snapshot?.selected?.modelId ?? null}
				onSelectModel={(modelId) => postAndReload("/_ultron-roam/providers/select", { accountId: activeAccountId, modelId })}
			/>
		</section>
	);
}
