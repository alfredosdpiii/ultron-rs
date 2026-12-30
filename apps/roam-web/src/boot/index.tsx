import { Button } from "@base-ui/react/button";
import * as v1web from "@ultron/roam/v1/web";
import { createErrorReport, type BaseBundleMeta, type ConnectionState, type ErrorReport, type RouteScope } from "@ultron/roam/v1/web";
import * as React from "react";
import { Fragment, type ReactNode, useState } from "react";
import * as ReactDom from "react-dom";
import * as ReactDomClient from "react-dom/client";
import { type PeerIdentityReport, verifySingletonPeers } from "../assets/index.ts";
import { type ChordBrowserClient, createChordBrowserClient } from "../client/index.ts";
import { createPageEngines } from "../engines/index.ts";
import { FrameNavigation, writeStoredBearerToken } from "../frame/FrameShell.tsx";
import { useHostBridge } from "../host/context.ts";
import { HostBridgeProvider } from "../host/HostBridgeProvider.tsx";
import { createI18nRuntime, type I18nRuntime } from "../i18n/index.ts";
import { LocaleSelector } from "../i18n/LocaleControls.tsx";
import { I18nProvider, useI18n } from "../i18n_hook/index.ts";
import { ShellBindingsHost } from "../keys/host.tsx";
import { type PwaStatus, registerPwaShell } from "../pwa/index.ts";
import { type PageRouterController, createPageRouter, followLinks } from "../router/index.ts";
import { SlotHost } from "../slots/index.tsx";
import { useChordClientState, useMountEffect, useRouteScope } from "./hooks.ts";

export type BaseMetaResult = {
	readonly meta: BaseBundleMeta;
	readonly error?: string;
};

export async function fetchBaseBundleMeta(fetchImpl: typeof fetch = globalThis.fetch): Promise<BaseMetaResult> {
	const fallback: BaseBundleMeta = { baseHash: "local", pluginBundleHash: "local", generation: 1 };
	if (!fetchImpl) return { meta: fallback, error: "fetch unavailable" };
	try {
		const res = await fetchImpl("/_chord/web/base", { cache: "no-store" });
		if (!res.ok) return { meta: fallback, error: `HTTP ${res.status}` };
		const parsed = (await res.json()) as Partial<BaseBundleMeta>;
		return {
			meta: {
				baseHash: typeof parsed.baseHash === "string" ? parsed.baseHash : fallback.baseHash,
				pluginBundleHash: typeof parsed.pluginBundleHash === "string" ? parsed.pluginBundleHash : fallback.pluginBundleHash,
				generation: typeof parsed.generation === "number" ? parsed.generation : fallback.generation,
				fixtureFingerprint: typeof parsed.fixtureFingerprint === "string" ? parsed.fixtureFingerprint : undefined,
			},
		};
	} catch (err) {
		return { meta: fallback, error: err instanceof Error ? err.message : String(err) };
	}
}

export function SignedOutView(): ReactNode {
	const t = useI18n();
	return (
		<main className="roam-main" data-testid="signed-out-view">
			<section className="roam-card">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{t("pi.page.signedOut")}
				</h1>
				<p>{t("pi.page.signInHere")}</p>
				<p>{t("pi.page.ownerLink")}</p>
			</section>
		</main>
	);
}

export function TooOldView({ onReload }: { readonly onReload: () => void }): ReactNode {
	const t = useI18n();
	return (
		<main className="roam-main" data-testid="too-old-view">
			<section className="roam-card">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{t("pi.page.tooOld")}
				</h1>
				<p>{t("pi.page.updateBrowser")}</p>
				<div className="roam-actions">
					<Button className="roam-btn roam-btn-primary" onClick={onReload}>
						{t("pi.shell.action.reload")}
					</Button>
				</div>
			</section>
		</main>
	);
}

export function NoRootView(): ReactNode {
	const t = useI18n();
	return (
		<main className="roam-main" data-testid="no-root-view">
			<section className="roam-card">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{t("pi.page.noRoot")}
				</h1>
				<p>{t("pi.page.noRootRepair")}</p>
			</section>
		</main>
	);
}

export function RemountAtApplies({ generation, children }: { readonly generation: number; readonly children: ReactNode }): ReactNode {
	return <Fragment key={generation}>{children}</Fragment>;
}

const STATUS_KEY: Readonly<Record<ConnectionState, string>> = {
	connecting: "pi.shell.status.connecting",
	connected: "pi.shell.status.connected",
	reconnecting: "pi.shell.status.reconnecting",
	disconnected: "pi.shell.status.disconnected",
	outdated: "pi.shell.status.outdated",
	"signed-out": "pi.shell.status.signedOut",
};

const NAV_ITEMS = [
	{ href: "/", key: "pi.shell.nav.home" },
	{ href: "/files", key: "pi.shell.nav.files" },
	{ href: "/composer", key: "pi.shell.nav.composer" },
	{ href: "/fixture/alpha", key: "pi.shell.nav.alpha" },
	{ href: "/fixture/beta", key: "pi.shell.nav.beta" },
	{ href: "/unknown/view", key: "pi.shell.nav.unknown" },
] as const;

function ShellHeader({ scope, onTriggerFault }: { readonly scope: RouteScope; readonly onTriggerFault: () => void }): ReactNode {
	const t = useI18n();
	return (
		<header className="roam-header">
			<a className="roam-brand" href="/">
				{t("pi.shell.brand")}
			</a>
			<nav className="roam-nav" aria-label={t("pi.shell.nav.label")}>
				{NAV_ITEMS.map((item) => (
					<a
						key={item.href}
						className="roam-nav-link"
						href={item.href}
						aria-current={scope.path === item.href ? "page" : undefined}
					>
						{t(item.key)}
					</a>
				))}
				<Button className="roam-btn" data-testid="trigger-fault-btn" onClick={onTriggerFault}>
					{t("pi.shell.nav.fault")}
				</Button>
			</nav>
			<LocaleSelector />
		</header>
	);
}

function ShellBanners({
	connState,
	generation,
	pwa,
	onReload,
}: {
	readonly connState: ConnectionState;
	readonly generation: number;
	readonly pwa: PwaStatus;
	readonly onReload: () => void;
}): ReactNode {
	const t = useI18n();
	return (
		<>
			{connState === "outdated" ? (
				<div className="roam-banner" role="status" data-testid="outdated-banner">
					<span>{t("pi.shell.banner.outdated", { generation })}</span>
					<Button className="roam-btn roam-btn-primary" onClick={onReload}>
						{t("pi.shell.action.reload")}
					</Button>
				</div>
			) : null}
			{pwa.offline ? (
				<div className="roam-banner" role="status" data-testid="offline-banner">
					<span>{t("pi.shell.banner.offline")}</span>
				</div>
			) : null}
			{pwa.updateAvailable ? (
				<div className="roam-banner" role="status" data-testid="sw-update-banner">
					<span>{t("pi.shell.banner.swUpdate")}</span>
				</div>
			) : null}
		</>
	);
}

function StatusStrip({
	client,
	navMode,
	connState,
	activeSubs,
	generation,
}: {
	readonly client: ChordBrowserClient;
	readonly navMode: string;
	readonly connState: ConnectionState;
	readonly activeSubs: number;
	readonly generation: number;
}): ReactNode {
	const t = useI18n();
	return (
		<div className="roam-status-bar" data-testid="status-bar">
			<span data-testid="conn-state">{t(STATUS_KEY[connState])}</span>
			<span data-testid="active-subs">{t("pi.shell.metrics.subs", { count: activeSubs })}</span>
			<span data-testid="shell-gen">{t("pi.shell.metrics.gen", { generation })}</span>
			<span data-testid="router-mode">{t("pi.shell.metrics.engine", { mode: navMode })}</span>
			<Button className="roam-btn" data-testid="disconnect-btn" onClick={() => client.disconnect()}>
				{t("pi.shell.action.disconnect")}
			</Button>
			<Button className="roam-btn" data-testid="reconnect-btn" onClick={() => client.connect()}>
				{t("pi.shell.action.reconnect")}
			</Button>
		</div>
	);
}

function HostAwareFrameNavigation({
	scope,
	onNavigate,
}: {
	readonly scope: RouteScope;
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	const { snapshot } = useHostBridge();
	return <FrameNavigation scope={scope} onNavigate={onNavigate} phoneRailOverride={snapshot.phoneRail} />;
}

export type RoamShellAppProps = {
	readonly router: PageRouterController;
	readonly client: ChordBrowserClient;
	readonly onReportError: (report: ErrorReport) => void;
	readonly onInteractive?: () => void;
};

export function RoamShellApp({ router, client, onReportError, onInteractive }: RoamShellAppProps): ReactNode {
	const [engines] = useState(() => createPageEngines());
	const scope = useRouteScope(router);
	const snap = useChordClientState(client);
	const [faultArmed, setFaultArmed] = useState(false);
	const [pwa, setPwa] = useState<PwaStatus>({
		supported: false,
		registered: false,
		scope: null,
		updateAvailable: false,
		offline: false,
		manifestOk: false,
	});

	useMountEffect(() => {
		const unsubLinks = followLinks(router);
		client.connect();
		void registerPwaShell({ onChange: setPwa });
		onInteractive?.();
		return () => unsubLinks();
	});

	const navMode = router.isUsingNavigationApi() ? "navigation-api" : "history-fallback";

	return (
		<div className="roam-shell" data-testid="roam-shell">
			<ShellHeader scope={scope} onTriggerFault={() => setFaultArmed(true)} />
			<StatusStrip
				client={client}
				navMode={navMode}
				connState={snap.state}
				activeSubs={snap.activeSubs}
				generation={snap.generation}
			/>
			<ShellBindingsHost onNavigateHome={() => router.navigate("/")} />
			<ShellBanners
				connState={snap.state}
				generation={snap.generation}
				pwa={pwa}
				onReload={() => globalThis.location?.reload()}
			/>
			<HostBridgeProvider router={router}>
				<div className="roam-frame-layout">
					<HostAwareFrameNavigation scope={scope} onNavigate={(href) => router.navigate(href)} />
					<RemountAtApplies generation={snap.generation}>
						<SlotHost
							scope={scope}
							client={client}
							engines={engines}
							faultArmed={faultArmed}
							onFault={(pluginId, error) => onReportError(createErrorReport(`facet:${pluginId}`, error))}
							onClearFault={() => setFaultArmed(false)}
							onNavigate={(href) => router.navigate(href)}
						/>
					</RemountAtApplies>
				</div>
			</HostBridgeProvider>
		</div>
	);
}

declare global {
	interface Window {
		__ROAM_PEER_CHECK__?: PeerIdentityReport;
		__ROAM_BOOT_MS__?: number;
		__ROAM_ERRORS__?: ErrorReport[];
		__ROAM_CLIENT__?: ChordBrowserClient;
		__ROAM_ROUTER__?: PageRouterController;
		__ROAM_SET_TOKEN__?: (token: string | null) => void;
		__ROAM_I18N__?: I18nRuntime;
	}
}

export async function mountRoamShell(rootEl: HTMLElement): Promise<void> {
	performance.mark("roam:boot:start");
	window.__ROAM_PEER_CHECK__ = verifySingletonPeers(React, ReactDom, v1web);
	const errorLog: ErrorReport[] = [];
	window.__ROAM_ERRORS__ = errorLog;

	const { meta } = await fetchBaseBundleMeta();
	const router = createPageRouter(meta.generation);
	const client = createChordBrowserClient({
		expectedGeneration: meta.generation,
		fixtureFingerprint: meta.fixtureFingerprint,
	});
	window.__ROAM_ROUTER__ = router;
	window.__ROAM_CLIENT__ = client;
	window.__ROAM_SET_TOKEN__ = writeStoredBearerToken;

	const i18nRuntime = createI18nRuntime({
		initialLocale: window.localStorage?.getItem("roam.locale.choice") ?? globalThis.navigator?.language ?? "en",
	});
	window.__ROAM_I18N__ = i18nRuntime;

	let measured = false;
	const markInteractive = (): void => {
		if (measured) return;
		measured = true;
		performance.mark("roam:interactive");
		window.__ROAM_BOOT_MS__ = performance.measure("roam:cold-boot", "roam:boot:start", "roam:interactive").duration;
	};

	const root = ReactDomClient.createRoot(rootEl, {
		onCaughtError: (error) => errorLog.push(createErrorReport("react:caught", error)),
		onUncaughtError: (error) => errorLog.push(createErrorReport("react:uncaught", error)),
	});

	root.render(
		<I18nProvider runtime={i18nRuntime}>
			<RoamShellApp
				router={router}
				client={client}
				onReportError={(report) => errorLog.push(report)}
				onInteractive={markInteractive}
			/>
		</I18nProvider>,
	);
}
