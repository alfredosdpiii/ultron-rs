import { Button } from "@base-ui/react/button";
import type { HostBridgeSnapshot, HostSignInState, NavigationHandoffResult } from "@ultron/roam/host";
import { type ReactNode, useState } from "react";
import { writeStoredBearerToken } from "../frame/model.ts";
import { useHostBridge } from "./context.ts";

function HostSummarySection({ snapshot }: { readonly snapshot: HostBridgeSnapshot }): ReactNode {
	const caps = snapshot.capabilities.length > 0 ? snapshot.capabilities.join(", ") : "none";
	return (
		<>
			{snapshot.hostKind === "standalone" ? (
				<div className="roam-banner" role="status" data-testid="host-bridge-standalone-banner">
					Running in standalone browser mode. Navigation, phone rail, and sign-in use standard browser behavior.
				</div>
			) : null}
			<dl className="roam-kv-list" data-testid="host-bridge-summary">
				<dt>Mode</dt>
				<dd data-testid="host-bridge-mode">{snapshot.mode}</dd>
				<dt>Host Shell</dt>
				<dd data-testid="host-bridge-kind">{snapshot.hostKind}</dd>
				<dt>Bound Origin</dt>
				<dd data-testid="host-bridge-origin">{snapshot.boundOrigin ?? "none"}</dd>
				<dt>Session</dt>
				<dd data-testid="host-bridge-session">{snapshot.sessionId ?? "none"}</dd>
				<dt>Capabilities</dt>
				<dd data-testid="host-bridge-capabilities">{caps}</dd>
			</dl>
		</>
	);
}

function HostSignInSection({
	signIn,
	onPageSignOut,
}: {
	readonly signIn: HostSignInState;
	readonly onPageSignOut: () => void;
}): ReactNode {
	const status = signIn.authenticated ? "authenticated" : "signed-out";
	const account = signIn.accountId ?? "none";
	return (
		<section className="roam-subcard" data-testid="host-bridge-signin-section">
			<h2>Sign-in Custody</h2>
			<p data-testid="host-bridge-signin-custody">Custody: {signIn.custody}</p>
			<p data-testid="host-bridge-signin-status">Status: {status}</p>
			<p data-testid="host-bridge-signin-account">Account: {account}</p>
			{signIn.revokedReason ? <p data-testid="host-bridge-signin-revoked">Revoked: {signIn.revokedReason}</p> : null}
			{signIn.custody === "page" ? (
				<Button className="roam-btn" data-testid="host-bridge-page-signout-btn" onClick={onPageSignOut}>
					Sign out (page)
				</Button>
			) : null}
		</section>
	);
}

function HandoffResultView({ result }: { readonly result: NavigationHandoffResult | null }): ReactNode {
	if (!result) return null;
	return (
		<p data-testid="host-bridge-handoff-result">
			handled={String(result.handled)} fallback={result.fallback} href={result.resolvedHref}
		</p>
	);
}

function NavigationHandoffSection({
	onNavigate,
}: {
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	const { client } = useHostBridge();
	const [href, setHref] = useState("/sessions");
	const [result, setResult] = useState<NavigationHandoffResult | null>(null);
	const [busy, setBusy] = useState(false);

	const runHandoff = async (): Promise<void> => {
		setBusy(true);
		const res = await client.requestNavigationHandoff({ href, target: "in-place" });
		setResult(res);
		setBusy(false);
		if (!res.handled && res.fallback === "router") onNavigate(res.resolvedHref);
	};

	return (
		<section className="roam-subcard" data-testid="host-bridge-handoff-section">
			<h2>Navigation Handoff</h2>
			<div className="roam-actions">
				<input
					type="text"
					value={href}
					onChange={(e) => setHref(e.target.value)}
					data-testid="host-bridge-handoff-input"
					aria-label="Handoff route"
				/>
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="host-bridge-handoff-btn"
					disabled={busy}
					onClick={() => void runHandoff()}
				>
					Request Handoff
				</Button>
			</div>
			<HandoffResultView result={result} />
		</section>
	);
}

function DiagnosticsSection({ snapshot }: { readonly snapshot: HostBridgeSnapshot }): ReactNode {
	return (
		<section className="roam-subcard" data-testid="host-bridge-security-stats">
			<h2>Bridge Diagnostics</h2>
			<p data-testid="host-bridge-spoofed-count">Rejected spoofed: {snapshot.rejectedSpoofedCount}</p>
			<p data-testid="host-bridge-unknown-count">Ignored unknown: {snapshot.ignoredUnknownCount}</p>
			<p data-testid="host-bridge-rpc-count">Completed RPCs: {snapshot.rpcCompletedCount}</p>
		</section>
	);
}

export function HostBridgeView({
	onNavigate,
}: {
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	const { client, snapshot } = useHostBridge();
	const rail = snapshot.phoneRail;
	const railSummary = rail.active
		? `active (hidden=${String(rail.hidden)}, lead=${rail.reserveLeadingPx}px, trail=${rail.reserveTrailingPx}px, bottom=${rail.safeAreaBottomPx}px)`
		: "inactive (standard phone rail)";

	return (
		<section className="roam-card" data-testid="host-bridge-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Host Bridge
			</h1>
			<HostSummarySection snapshot={snapshot} />
			<HostSignInSection
				signIn={snapshot.signIn}
				onPageSignOut={() => {
					writeStoredBearerToken(null);
					client.notifySignedOut();
				}}
			/>
			<section className="roam-subcard" data-testid="host-bridge-phone-rail-section">
				<h2>Phone Rail Override</h2>
				<p data-testid="host-bridge-phone-rail-status">{railSummary}</p>
			</section>
			<NavigationHandoffSection onNavigate={onNavigate} />
			<DiagnosticsSection snapshot={snapshot} />
		</section>
	);
}
