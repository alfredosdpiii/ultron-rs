import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { apiRequest } from "../frame/model.ts";
import type { ProviderAccountView, ProviderKindDescriptor } from "./model.ts";

type AccountFormState = {
	readonly kind: string;
	readonly accountId: string;
	readonly label: string;
	readonly secret: string;
	readonly endpoint: string;
};

const INITIAL_FORM: AccountFormState = {
	kind: "openai-compatible",
	accountId: "local-stream",
	label: "Local Streaming Provider",
	secret: "",
	endpoint: "",
};

async function submitAccountForm(
	form: AccountFormState,
	selectedKind: ProviderKindDescriptor | null,
): Promise<{ readonly ok: true } | { readonly ok: false; readonly message: string }> {
	const isOAuth =
		Boolean(selectedKind?.supportedSignInSources.includes("oauth-grant")) &&
		!selectedKind?.supportedSignInSources.includes("api-key");
	const endpointUrl = form.endpoint.trim() || undefined;
	const accountId = form.accountId.trim();
	const label = form.label.trim() || accountId;
	const path = isOAuth ? "/_ultron-roam/providers/accounts/oauth" : "/_ultron-roam/providers/accounts/api-key";
	const payload = isOAuth
		? { accountId, providerKind: form.kind, label, grantId: `grant-${accountId}`, accessToken: form.secret, endpointUrl }
		: { accountId, providerKind: form.kind, label, apiKey: form.secret, endpointUrl };
	const res = await apiRequest<{ readonly account: ProviderAccountView }>("POST", path, payload);
	return res.ok ? { ok: true } : { ok: false, message: res.message };
}

export function AccountFormCard({
	kinds,
	onSaved,
	onError,
}: {
	readonly kinds: readonly ProviderKindDescriptor[];
	readonly onSaved: () => Promise<void>;
	readonly onError: (msg: string) => void;
}): ReactNode {
	const [form, setForm] = useState<AccountFormState>(INITIAL_FORM);
	const selectedKind = kinds.find((k) => k.kind === form.kind) ?? null;

	const patch = (partial: Partial<AccountFormState>): void => {
		setForm((prev) => ({ ...prev, ...partial }));
	};

	const onSubmit = async (): Promise<void> => {
		const res = await submitAccountForm(form, selectedKind);
		if (!res.ok) {
			onError(res.message);
			return;
		}
		patch({ secret: "" });
		await onSaved();
	};

	return (
		<div className="roam-card" data-testid="provider-account-form">
			<h2>Add Provider Account</h2>
			<div className="roam-actions">
				<select
					aria-label="Provider kind"
					data-testid="provider-kind-select"
					value={form.kind}
					onChange={(e) => patch({ kind: e.target.value })}
				>
					{kinds.map((k) => (
						<option key={k.kind} value={k.kind}>
							{k.label}
						</option>
					))}
				</select>
				<input
					type="text"
					aria-label="Account ID"
					placeholder="Account ID"
					data-testid="provider-account-id"
					value={form.accountId}
					onChange={(e) => patch({ accountId: e.target.value })}
				/>
				<input
					type="text"
					aria-label="Label"
					placeholder="Display label"
					data-testid="provider-account-label"
					value={form.label}
					onChange={(e) => patch({ label: e.target.value })}
				/>
				<input
					type="password"
					aria-label="API key or token"
					placeholder="API key or OAuth token (stored in vault)"
					data-testid="provider-secret-input"
					value={form.secret}
					onChange={(e) => patch({ secret: e.target.value })}
				/>
				<input
					type="text"
					aria-label="Endpoint URL"
					placeholder={selectedKind ? selectedKind.defaultEndpoint : "Endpoint URL"}
					data-testid="provider-endpoint-input"
					value={form.endpoint}
					onChange={(e) => patch({ endpoint: e.target.value })}
				/>
				<Button className="roam-btn" data-testid="provider-add-account-btn" onClick={() => void onSubmit()}>
					Save Account
				</Button>
			</div>
			{selectedKind ? <p data-testid="provider-login-copy">{selectedKind.loginCopy}</p> : null}
		</div>
	);
}
