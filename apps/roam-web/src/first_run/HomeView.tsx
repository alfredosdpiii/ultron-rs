import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { useI18n } from "../i18n_hook/index.ts";
import { focusRouteHeading } from "../router/index.ts";
import { loadFirstRunData, type LoadedFirstRunData } from "./api.ts";
import { FirstRunView } from "./FirstRunView.tsx";
import {
	buildHomeTiles,
	createInitialFirstRunState,
	type FirstRunState,
	type HomeAppTile,
	type HomeProjectTile,
	readPersistedFirstRunState,
	reconcileFirstRunState,
	resolveLandingSurface,
	writePersistedFirstRunState,
} from "./model.ts";
import { readQueryParam } from "./StepPanels.tsx";

declare global {
	interface Window {
		__ROAM_HOME_RENDER_MS__?: number;
	}
}

export type HomeViewProps = {
	readonly onNavigate: (href: string) => void;
};

function AppTilesGrid(props: {
	readonly tiles: readonly HomeAppTile[];
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	return (
		<div className="roam-home-tiles" data-testid="home-app-tiles">
			{props.tiles.map((tile) => (
				<Button
					key={tile.id}
					className="roam-home-tile"
					data-testid={`home-app-tile-${tile.id}`}
					onClick={() => props.onNavigate(tile.href)}
				>
					<span className="roam-home-tile-title">{tile.title}</span>
					<span className="roam-home-tile-desc">{tile.description}</span>
				</Button>
			))}
		</div>
	);
}

function ProjectTilesGrid(props: {
	readonly tiles: readonly HomeProjectTile[];
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	if (props.tiles.length === 0) {
		return <p data-testid="home-projects-empty">No projects yet.</p>;
	}
	return (
		<div className="roam-home-tiles" data-testid="home-project-tiles">
			{props.tiles.map((proj) => (
				<Button
					key={proj.id}
					className="roam-home-tile"
					data-testid={`home-project-tile-${proj.id}`}
					onClick={() => props.onNavigate(proj.href)}
				>
					<span className="roam-home-tile-title">{proj.name}</span>
					<span className="roam-home-tile-desc">{proj.kind}</span>
				</Button>
			))}
		</div>
	);
}

export function HomeView(props: HomeViewProps): ReactNode {
	const [loaded, setLoaded] = useState<{
		readonly data: LoadedFirstRunData | null;
		readonly state: FirstRunState | null;
	}>({ data: null, state: null });

	const rawCount = Number.parseInt(readQueryParam("apps"), 10);
	const targetAppCount = Number.isFinite(rawCount) && rawCount > 0 ? rawCount : 0;

	useMountEffect(() => {
		performance.mark("roam:home:start");
		focusRouteHeading();
		let alive = true;
		void loadFirstRunData().then((data) => {
			if (!alive) return;
			const persisted = readPersistedFirstRunState();
			const state = persisted
				? reconcileFirstRunState(persisted, data.facts)
				: createInitialFirstRunState(data.facts);
			writePersistedFirstRunState(state);
			setLoaded({ data, state });
			requestAnimationFrame(() => {
				performance.mark("roam:home:interactive");
				const measure = performance.measure("roam:home:render", "roam:home:start", "roam:home:interactive");
				window.__ROAM_HOME_RENDER_MS__ = measure.duration;
			});
		});
		return () => {
			alive = false;
		};
	});

	const things = loaded.data?.things;
	const tiles = buildHomeTiles(things ? things.offers : [], things ? things.objects : [], targetAppCount);
	const t = useI18n();
	const surface = loaded.state ? resolveLandingSurface(loaded.state) : "owner_home";

	if (surface === "invitee_home") {
		return (
			<section className="roam-card roam-home-section" data-testid="home-view">
				<div data-testid="invitee-home-view">
					<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
						{t("pi.home.title")}
					</h1>
					<p data-testid="invitee-home-notice">
						{t("pi.home.inviteeNotice")}
					</p>
					<AppTilesGrid tiles={tiles.appTiles} onNavigate={props.onNavigate} />
				</div>
			</section>
		);
	}

	return (
		<section className="roam-card roam-home-section" data-testid="home-view">
			<div className="roam-first-run-header">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{t("pi.home.title")}
				</h1>
				{loaded.state?.role === "owner" ? (
					<Button
						className="roam-btn"
						data-testid="home-open-onboarding-btn"
						onClick={() => props.onNavigate("/onboarding")}
					>
						{surface === "owner_tour" ? t("pi.home.continueWalkthrough") : t("pi.home.setupWalkthrough")}
					</Button>
				) : null}
			</div>

			{surface === "owner_tour" ? <FirstRunView onNavigate={props.onNavigate} embedded /> : null}

			<div className="roam-admin-stack">
				<h2 data-testid="home-apps-heading">{t("pi.home.appsHeading", { count: tiles.appTiles.length })}</h2>
				<AppTilesGrid tiles={tiles.appTiles} onNavigate={props.onNavigate} />
			</div>

			<div className="roam-admin-stack">
				<h2 data-testid="home-projects-heading">{t("pi.home.projectsHeading", { count: tiles.projectTiles.length })}</h2>
				<ProjectTilesGrid tiles={tiles.projectTiles} onNavigate={props.onNavigate} />
			</div>
		</section>
	);
}
