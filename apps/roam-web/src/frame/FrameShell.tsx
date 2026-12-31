import { Button } from "@base-ui/react/button";
import type { PhoneRailOverride } from "@ultron/roam/host";
import type { RouteScope } from "@ultron/roam/v1/web";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { useI18n } from "../i18n_hook/index.ts";
import {
	APP_TILES,
	ATOMIC_ACTIVATION_UNIT,
	type PluginOffer,
	type ThingsSnapshot,
	apiRequest,
	canToggleOffer,
	resolveFacetAvailability,
	writeStoredBearerToken,
} from "./model.ts";

export { writeStoredBearerToken } from "./model.ts";

const TILE_LABEL_KEYS: Readonly<Record<string, string>> = {
	home: "pi.frame.tile.home",
	onboarding: "pi.frame.tile.onboarding",
	coding: "pi.frame.tile.coding",
	sessions: "pi.frame.tile.sessions",
	files: "pi.frame.tile.files",
	composer: "pi.frame.tile.composer",
	share: "pi.frame.tile.share",
	plugins: "pi.frame.tile.plugins",
	settings: "pi.frame.tile.settings",
	me: "pi.frame.tile.me",
	terminals: "pi.frame.tile.terminals",
	transcript: "pi.frame.tile.transcript",
	subagents: "pi.frame.tile.subagents",
	canvas: "pi.frame.tile.canvas",
	widgets: "pi.frame.tile.widgets",
	markdown: "pi.frame.tile.markdown",
	changes: "pi.frame.tile.changes",
	providers: "pi.frame.tile.providers",
	harness: "pi.frame.tile.harness",
	"host-bridge": "pi.frame.tile.hostBridge",
};

export function FrameNavigation({
	scope,
	onNavigate,
	phoneRailOverride,
}: {
	readonly scope: RouteScope;
	readonly onNavigate: (href: string) => void;
	readonly phoneRailOverride?: PhoneRailOverride;
}): ReactNode {
	const t = useI18n();
	const [switcherOpen, setSwitcherOpen] = useState(false);
	const tileLabel = (tile: { readonly id: string; readonly label: string }): string => {
		const key = TILE_LABEL_KEYS[tile.id];
		return key ? t(key) : tile.label;
	};

	return (
		<>
			<aside className="roam-sidebar" aria-label={t("pi.frame.workspaceFrame")} data-testid="desktop-sidebar">
				<div className="roam-sidebar-top">
					<Button
						className="roam-btn"
						data-testid="app-switcher-btn"
						aria-expanded={switcherOpen}
						onClick={() => setSwitcherOpen((prev) => !prev)}
					>
						{t("pi.frame.apps")}
					</Button>
				</div>
				{switcherOpen ? (
					<div className="roam-app-tiles" data-testid="app-switcher-tiles" role="region" aria-label={t("pi.frame.appSwitcher")}>
						{APP_TILES.map((tile) => (
							<a
								key={tile.id}
								href={tile.href}
								className="roam-app-tile"
								data-testid={`tile-${tile.id}`}
								onClick={(e) => {
									e.preventDefault();
									setSwitcherOpen(false);
									onNavigate(tile.href);
								}}
							>
								<span>{tileLabel(tile)}</span>
								<small>{tile.pluginId}</small>
							</a>
						))}
					</div>
				) : null}
				<nav className="roam-sidebar-nav" aria-label={t("pi.frame.frameNavigation")}>
					{APP_TILES.map((tile) => (
						<a
							key={tile.id}
							href={tile.href}
							className="roam-nav-link"
							data-testid={`sidebar-${tile.id}`}
							aria-current={scope.path === tile.href || (tile.id === "share" && scope.path.startsWith("/share")) ? "page" : undefined}
						>
							{tileLabel(tile)}
						</a>
					))}
				</nav>
			</aside>
			{phoneRailOverride?.active && phoneRailOverride.hidden ? null : (
				<nav
					className="roam-phone-rail"
					aria-label={t("pi.frame.phoneNavigation")}
					data-testid="phone-rail"
					data-host-override={phoneRailOverride?.active ? "true" : "false"}
					style={
						phoneRailOverride?.active
							? {
									paddingLeft: `${phoneRailOverride.reserveLeadingPx}px`,
									paddingRight: `${phoneRailOverride.reserveTrailingPx}px`,
									paddingBottom: `${phoneRailOverride.safeAreaBottomPx}px`,
								}
							: undefined
					}
				>
					{(phoneRailOverride?.active && phoneRailOverride.customItems
						? phoneRailOverride.customItems
						: APP_TILES.filter((t) => t.mobileVisible)
					).map((tile) => (
						<a
							key={tile.id}
							href={tile.href}
							className="roam-phone-rail-link"
							data-testid={`phone-rail-${tile.id}`}
							aria-current={
								scope.path === tile.href || (tile.id === "share" && scope.path.startsWith("/share")) ? "page" : undefined
							}
						>
							{tileLabel(tile)}
						</a>
					))}
				</nav>
			)}
		</>
	);
}

export function PluginsView(): ReactNode {
	const [offers, setOffers] = useState<readonly PluginOffer[]>([]);
	const [error, setError] = useState<string | null>(null);
	const [loading, setLoading] = useState(true);

	const loadOffers = async (): Promise<void> => {
		setLoading(true);
		const res = await apiRequest<ThingsSnapshot>("GET", "/_ultron-roam/things-admin/snapshot");
		if (res.ok) {
			setOffers(res.data.offers);
			setError(null);
		} else {
			setError(res.message);
		}
		setLoading(false);
	};

	useMountEffect(() => {
		void loadOffers();
	});

	const onToggle = async (offer: PluginOffer): Promise<void> => {
		const check = canToggleOffer(offer, !offer.enabled);
		if (!check.ok) {
			setError(check.reason ?? "Offer cannot be toggled");
			return;
		}
		const res = await apiRequest<PluginOffer>("POST", "/_ultron-roam/things-admin/offers/toggle", {
			id: offer.id,
			enabled: !offer.enabled,
		});
		if (res.ok) {
			setOffers((prev) => prev.map((o) => (o.id === res.data.id ? res.data : o)));
			setError(null);
		} else {
			setError(res.message);
		}
	};

	return (
		<section className="roam-card" data-testid="plugins-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Plugins &amp; Offers
			</h1>
			<p data-testid="atomic-unit-badge">
				Atomic built-in activation unit: <code>{ATOMIC_ACTIVATION_UNIT.join(" + ")}</code>
			</p>
			{error ? (
				<div className="roam-inline-error" role="alert" data-testid="plugins-error">
					{error}
				</div>
			) : null}
			{loading ? <p>Loading plugin offers…</p> : null}
			<ul className="roam-admin-list" data-testid="plugins-offer-list">
				{offers.map((offer) => (
					<li key={offer.id} className="roam-keys-row" data-testid={`offer-row-${offer.id}`}>
						<div>
							<div className="roam-keys-cmd-title">
								{offer.title} <code>({offer.id})</code>
							</div>
							<div className="roam-keys-cmd-meta">
								{offer.description}
								{!offer.available ? " · Unavailable facet" : offer.optIn ? " · Opt-in" : " · Core"}
							</div>
						</div>
						<Button
							className="roam-btn"
							data-testid={`offer-toggle-${offer.id}`}
							disabled={!offer.available}
							onClick={() => void onToggle(offer)}
						>
							{!offer.available ? "Unavailable" : offer.enabled ? "Disable" : "Enable"}
						</Button>
					</li>
				))}
			</ul>
		</section>
	);
}

export function FacetFallbackView({ pluginId }: { readonly pluginId: string }): ReactNode {
	const [offers, setOffers] = useState<readonly PluginOffer[]>([]);
	useMountEffect(() => {
		void apiRequest<ThingsSnapshot>("GET", "/_ultron-roam/things-admin/snapshot").then((res) => {
			if (res.ok) setOffers(res.data.offers);
		});
	});
	const resolved = resolveFacetAvailability(offers, pluginId);
	return (
		<section className="roam-card" data-testid="facet-fallback-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				{resolved.status === "unavailable" ? resolved.fallbackTitle : resolved.offer.title}
			</h1>
			<p data-testid="facet-fallback-body">
				{resolved.status === "unavailable"
					? resolved.fallbackBody
					: resolved.status === "opt-in-disabled"
						? resolved.message
						: `Facet ${resolved.offer.id} is active.`}
			</p>
		</section>
	);
}

export function MeView(): ReactNode {
	const [snap, setSnap] = useState<ThingsSnapshot | null>(null);
	const [statusMsg, setStatusMsg] = useState<string | null>(null);

	const loadMe = async (): Promise<void> => {
		const res = await apiRequest<ThingsSnapshot>("GET", "/_ultron-roam/things-admin/snapshot");
		if (res.ok) {
			setSnap(res.data);
			setStatusMsg(null);
		} else {
			setStatusMsg(res.message);
		}
	};

	useMountEffect(() => {
		void loadMe();
	});

	const grantElevation = async (): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/elevation/grant", { ttlMs: 300000 });
		if (res.ok) {
			setStatusMsg("Elevation active for 5 minutes.");
			await loadMe();
		} else {
			setStatusMsg(res.message);
		}
	};

	const revokeElevation = async (): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/elevation/revoke", {});
		if (res.ok) {
			setStatusMsg("Elevation revoked.");
			await loadMe();
		} else {
			setStatusMsg(res.message);
		}
	};

	const signOut = (): void => {
		writeStoredBearerToken(null);
		setSnap(null);
		setStatusMsg("Signed out.");
	};

	return (
		<section className="roam-card" data-testid="me-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Me
			</h1>
			{statusMsg ? (
				<p className="roam-action-readout" data-testid="me-status">
					{statusMsg}
				</p>
			) : null}
			{snap ? (
				<div className="roam-admin-stack">
					<p data-testid="me-identity">
						Signed in as <strong>{snap.me.name}</strong> ({snap.me.role}) · <code>{snap.me.personId}</code>
					</p>
					<p data-testid="me-elevation-state">
						Elevation: {snap.elevation.active ? "Active" : "Locked"}
					</p>
					<div className="roam-actions">
						<Button className="roam-btn roam-btn-primary" data-testid="me-elevate-btn" onClick={() => void grantElevation()}>
							Grant elevation
						</Button>
						<Button className="roam-btn" data-testid="me-revoke-elev-btn" onClick={() => void revokeElevation()}>
							Revoke elevation
						</Button>
						<Button className="roam-btn" data-testid="me-signout-btn" onClick={signOut}>
							Sign out
						</Button>
					</div>
				</div>
			) : (
				<p data-testid="me-signed-out">Not signed in.</p>
			)}
		</section>
	);
}
