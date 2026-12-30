import { Button } from "@base-ui/react/button";
import { Component, type ErrorInfo, type ReactNode, useState } from "react";
import type { MessageTranslator, PageEngines, RouteScope } from "@ultron/roam/v1/web";
import { useMountEffect } from "../boot/hooks.ts";
import type { ChordBrowserClient } from "../client/index.ts";
import { ComposerView } from "../composer-slots/ComposerView.tsx";
import { SettingsView } from "../dialogs/SettingsView.tsx";
import { FilesView } from "../files/FilesView.tsx";
import { FirstRunView } from "../first_run/FirstRunView.tsx";
import { HomeView } from "../first_run/HomeView.tsx";
import { CodingWorkspaceView } from "../projects/CodingWorkspaceView.tsx";
import { TerminalPaneView } from "../xterm/TerminalPaneView.tsx";
import { HarnessView } from "../harness/HarnessView.tsx";
import { WidgetView } from "../widget_bridge/WidgetView.tsx";
import { SessionsView } from "../sessions/SessionsView.tsx";
import { TranscriptView } from "../stream/TranscriptView.tsx";
import { ModelToolsView } from "../model-tools/ModelToolsView.tsx";
import { DiffStackView } from "../diff/DiffStackView.tsx";
import { CanvasBoardView } from "../drawing/CanvasBoardView.tsx";
import { HostBridgeView } from "../host/HostBridgeView.tsx";
import { SubagentsView } from "../subagents/SubagentsView.tsx";
import { MarkdownDocView } from "../markdown/MarkdownDocView.tsx";
import { ProvidersView } from "../providers/ProvidersView.tsx";
import { FacetFallbackView, MeView, PluginsView } from "../frame/FrameShell.tsx";
import { matchFrameRoute } from "../frame/model.ts";
import { ShareView } from "../share/ShareView.tsx";
import { useI18n } from "../i18n_hook/index.ts";
import { focusRouteHeading, isKnownRoute } from "../router/index.ts";

type ErrorBoundaryProps = {
	readonly pluginId: string;
	readonly resetKey: string;
	readonly t: MessageTranslator;
	readonly onFault: (pluginId: string, error: Error) => void;
	readonly onClear: () => void;
	readonly children: ReactNode;
};

type ErrorBoundaryState = {
	readonly error: Error | null;
};

export class FacetErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
	override state: ErrorBoundaryState = { error: null };

	static getDerivedStateFromError(error: Error): ErrorBoundaryState {
		return { error };
	}

	override componentDidUpdate(prevProps: ErrorBoundaryProps): void {
		if (prevProps.resetKey !== this.props.resetKey && this.state.error !== null) {
			this.setState({ error: null });
		}
	}

	override componentDidCatch(error: Error, info: ErrorInfo): void {
		void info;
		this.props.onFault(this.props.pluginId, error);
	}

	override render(): ReactNode {
		if (!this.state.error) return this.props.children;
		return (
			<section className="roam-error-card" role="alert" data-testid="facet-error-boundary">
				<h2>{this.props.t("pi.shell.fixture.fault.title")}</h2>
				<p>{this.props.t("pi.shell.fixture.fault.body", { plugin: this.props.pluginId })}</p>
				<div className="roam-actions">
					<Button
						className="roam-btn"
						data-testid="clear-fault-btn"
						onClick={() => {
							this.setState({ error: null });
							this.props.onClear();
						}}
					>
						{this.props.t("pi.shell.action.resetFault")}
					</Button>
				</div>
			</section>
		);
	}
}

export function FixtureWorkspaceFacet({
	workspaceId,
	client,
	engines,
}: {
	readonly workspaceId: string;
	readonly client: ChordBrowserClient;
	readonly engines: PageEngines;
}): ReactNode {
	const t = useI18n();
	const topic = `fixture:${workspaceId}`;
	const [payload, setPayload] = useState("");
	const [diagramLen, setDiagramLen] = useState(0);

	useMountEffect(() => {
		focusRouteHeading();
		const unsub = client.subscribe(topic, (data) => setPayload(JSON.stringify(data)));
		let alive = true;
		void engines.diagrams.render(`${workspaceId} -> chord.v6`).then((res) => {
			if (alive) setDiagramLen(res.svg.length);
		});
		return () => {
			alive = false;
			unsub();
		};
	});

	const titleKey = workspaceId === "beta" ? "pi.shell.fixture.beta.title" : "pi.shell.fixture.alpha.title";
	const bodyKey = workspaceId === "beta" ? "pi.shell.fixture.beta.body" : "pi.shell.fixture.alpha.body";

	return (
		<section className="roam-card" data-testid={`fixture-${workspaceId}`}>
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				{t(titleKey)}
			</h1>
			<p>{t(bodyKey, { topic })}</p>
			{payload ? <pre className="roam-code-preview" data-testid="chord-payload">{payload}</pre> : null}
			{diagramLen > 0 ? <div className="roam-diagram-preview" data-testid="diagram-ready" data-svg-length={diagramLen} /> : null}
		</section>
	);
}

export function ThrowingFixtureFacet({
	client,
	armed,
}: {
	readonly client: ChordBrowserClient;
	readonly armed: boolean;
}): ReactNode {
	useMountEffect(() => client.subscribe("fixture:throwing", () => {}));
	if (armed) throw new Error("fixture-throwing simulated render failure");
	return null;
}

function StaticRouteCard({ known, path }: { readonly known: boolean; readonly path: string }): ReactNode {
	const t = useI18n();
	useMountEffect(() => {
		focusRouteHeading();
	});
	const testId = known ? "home-view" : "unknown-view";
	const heading = known ? t("pi.shell.home.title") : t("pi.shell.unknown.title");
	const body = known ? t("pi.shell.home.summary") : t("pi.shell.unknown.body", { path });
	return (
		<section className="roam-card" data-testid={testId}>
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				{heading}
			</h1>
			<p>{body}</p>
		</section>
	);
}

const STATIC_PATH_RENDERERS: Readonly<Record<string, (onNavigate: (href: string) => void) => ReactNode>> = {
	"/": (onNavigate) => <HomeView key="home-view" onNavigate={onNavigate} />,
	"/home": (onNavigate) => <HomeView key="home-view" onNavigate={onNavigate} />,
	"/onboarding": (onNavigate) => <FirstRunView key="first-run-view" onNavigate={onNavigate} />,
	"/files": () => <FilesView key="files-view" />,
	"/composer": () => <ComposerView key="composer-view" />,
	"/harness": () => <HarnessView key="harness-view" />,
	"/sessions": () => <SessionsView key="sessions-view" />,
	"/model-tools": () => <ModelToolsView key="model-tools-view" />,
	"/terminals": () => {
		const params = typeof window !== "undefined" ? new URLSearchParams(window.location.search) : null;
		const termId = params?.get("id") ?? undefined;
		return <TerminalPaneView key={`terminals-view-${termId ?? "new"}`} terminalId={termId} />;
	},
	"/transcript": () => <TranscriptView key="transcript-view" />,
	"/subagents": () => <SubagentsView key="subagents-view" />,
	"/canvas": () => <CanvasBoardView key="canvas-board-view" />,
	"/widgets": () => <WidgetView key="widgets-view" />,
	"/markdown": () => <MarkdownDocView key="markdown-doc-view" />,
	"/host-bridge": (onNavigate) => <HostBridgeView key="host-bridge-view" onNavigate={onNavigate} />,
	"/changes": () => <DiffStackView key="diff-stack-view" />,
	"/diff": () => <DiffStackView key="diff-stack-view" />,
};

function renderStaticPathSurface(path: string, onNavigate: (href: string) => void): ReactNode | null {
	const render = STATIC_PATH_RENDERERS[path];
	return render ? render(onNavigate) : null;
}

function renderMatchedSurface(
	scope: RouteScope,
	known: boolean,
	client: ChordBrowserClient,
	engines: PageEngines,
	onNavigate: (href: string) => void,
): ReactNode {
	const frameMatch = matchFrameRoute(scope.path);
	switch (frameMatch.kind) {
		case "things-admin":
			return <SettingsView key="settings-view" onOpenShare={(id) => onNavigate(`/share/${id}`)} />;
		case "model-providers":
			return <ProvidersView key="providers-view" />;
		case "plugins":
			return <PluginsView key="plugins-view" />;
		case "me":
			return <MeView key="me-view" />;
		case "share":
		case "object":
			return <ShareView key={`share-${frameMatch.objectId}`} objectId={frameMatch.objectId} onNavigate={onNavigate} />;
		case "coding":
			return <CodingWorkspaceView key="coding-workspace" routePath={scope.path} onNavigate={onNavigate} />;
		case "facet":
			return <FacetFallbackView key={`facet-${frameMatch.pluginId}`} pluginId={frameMatch.pluginId} />;
		case "other":
			break;
	}
	const staticSurface = renderStaticPathSurface(scope.path, onNavigate);
	if (staticSurface !== null) return staticSurface;
	if (scope.workspaceId && known) {
		return <FixtureWorkspaceFacet key={scope.workspaceId} workspaceId={scope.workspaceId} client={client} engines={engines} />;
	}
	return <StaticRouteCard key={scope.path} known={known} path={scope.path} />;
}

export function SlotHost({
	scope,
	client,
	engines,
	faultArmed,
	onFault,
	onClearFault,
	onNavigate,
}: {
	readonly scope: RouteScope;
	readonly client: ChordBrowserClient;
	readonly engines: PageEngines;
	readonly faultArmed: boolean;
	readonly onFault: (pluginId: string, error: Error) => void;
	readonly onClearFault: () => void;
	readonly onNavigate?: (href: string) => void;
}): ReactNode {
	const t = useI18n();
	const known = isKnownRoute(scope);
	const resetKey = `${scope.path}:${scope.generation}:${String(faultArmed)}`;
	const nav = onNavigate ?? (() => {});

	return (
		<main className="roam-main" data-testid="slot-host" data-route-path={scope.path}>
			{renderMatchedSurface(scope, known, client, engines, nav)}
			<FacetErrorBoundary pluginId="fixture-throwing" resetKey={resetKey} t={t} onFault={onFault} onClear={onClearFault}>
				{faultArmed ? <ThrowingFixtureFacet client={client} armed={faultArmed} /> : null}
			</FacetErrorBoundary>
		</main>
	);
}
