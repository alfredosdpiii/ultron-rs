import { type ReactNode, useCallback, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { WidgetFrame } from "./WidgetFrame.tsx";
import type { ErrorReport, PresentPerson, WidgetState, WidgetSummary } from "./types.ts";

type WidgetQuery = {
	readonly widgetId: string;
	readonly version: number;
	readonly principal: string;
	readonly name: string;
};

type TelemetryState = {
	readonly liveState: WidgetState | null;
	readonly people: readonly PresentPerson[];
	readonly sends: readonly { readonly id: string; readonly json: string }[];
	readonly errors: readonly ErrorReport[];
	readonly readyMs: string;
	readonly hydratedMs: string;
	readonly revoked: boolean;
};

const EMPTY_TELEMETRY: TelemetryState = {
	liveState: null,
	people: [],
	sends: [],
	errors: [],
	readyMs: "",
	hydratedMs: "",
	revoked: false,
};

function parseWidgetQuery(): WidgetQuery {
	if (typeof window === "undefined") {
		return { widgetId: "", version: 1, principal: "owner", name: "Owner" };
	}
	const params = new URLSearchParams(window.location.search);
	const widgetId = params.get("id") ?? "";
	const rawVer = Number(params.get("version") ?? "1");
	const version = Number.isInteger(rawVer) && rawVer >= 1 ? rawVer : 1;
	const principal = params.get("principal") ?? "owner";
	const name = params.get("name") ?? principal;
	return { widgetId, version, principal, name };
}

export function WidgetView(): ReactNode {
	const [widgets, setWidgets] = useState<readonly WidgetSummary[]>([]);
	const [selection, setSelection] = useState<WidgetQuery>(parseWidgetQuery);
	const [telemetry, setTelemetry] = useState<TelemetryState>(EMPTY_TELEMETRY);

	useMountEffect(() => {
		void fetch("/_ultron-roam/widgets/list")
			.then((res) => (res.ok ? res.json() : null))
			.then((data: { readonly widgets: readonly WidgetSummary[] } | null) => {
				if (!data) return;
				setWidgets(data.widgets);
				setSelection((prev) => {
					if (prev.widgetId || data.widgets.length === 0) return prev;
					const first = data.widgets[0];
					return first ? { ...prev, widgetId: first.widgetId, version: first.latestVersion } : prev;
				});
			});
	});

	const handleReady = useCallback((info: { readonly frameId: string; readonly readyMs: number; readonly hydratedMs: number }) => {
		setTelemetry((prev) => ({
			...prev,
			readyMs: info.readyMs.toFixed(2),
			hydratedMs: info.hydratedMs.toFixed(2),
		}));
	}, []);

	const handleState = useCallback((liveState: WidgetState) => {
		setTelemetry((prev) => ({ ...prev, liveState }));
	}, []);

	const handlePresence = useCallback((people: readonly PresentPerson[]) => {
		setTelemetry((prev) => ({ ...prev, people }));
	}, []);

	const handleSend = useCallback((payload: { readonly id: string; readonly json: string }) => {
		setTelemetry((prev) => ({ ...prev, sends: [...prev.sends, payload] }));
	}, []);

	const handleError = useCallback((report: ErrorReport) => {
		setTelemetry((prev) => {
			if (prev.errors.some((e) => e.kind === report.kind && e.text === report.text)) return prev;
			return { ...prev, errors: [...prev.errors, report] };
		});
	}, []);

	const handleRevoked = useCallback(() => {
		setTelemetry((prev) => ({ ...prev, revoked: true }));
	}, []);

	const activeWidget = widgets.find((w) => w.widgetId === selection.widgetId);

	return (
		<section className="roam-card" data-testid="widgets-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				HTML Widgets
			</h1>
			<div className="roam-actions" style={{ display: "flex", gap: "8px", flexWrap: "wrap", marginBottom: "12px" }}>
				<label>
					Widget:{" "}
					<select
						data-testid="widget-select"
						value={selection.widgetId}
						onChange={(e) => {
							const id = e.target.value;
							const found = widgets.find((w) => w.widgetId === id);
							setTelemetry(EMPTY_TELEMETRY);
							setSelection((prev) => ({
								...prev,
								widgetId: id,
								version: found ? found.latestVersion : 1,
							}));
						}}
					>
						<option value="">Select widget</option>
						{widgets.map((w) => (
							<option key={w.widgetId} value={w.widgetId}>
								{w.title} (v{w.latestVersion})
							</option>
						))}
					</select>
				</label>
				{activeWidget ? (
					<label>
						Version:{" "}
						<select
							data-testid="widget-version-select"
							value={selection.version}
							onChange={(e) => {
								setTelemetry(EMPTY_TELEMETRY);
								setSelection((prev) => ({ ...prev, version: Number(e.target.value) }));
							}}
						>
							{activeWidget.versions.map((v) => (
								<option key={v.version} value={v.version}>
									v{v.version}
								</option>
							))}
						</select>
					</label>
				) : null}
				<label>
					Principal:{" "}
					<input
						data-testid="widget-principal-input"
						value={selection.principal}
						onChange={(e) => {
							setTelemetry(EMPTY_TELEMETRY);
							setSelection((prev) => ({ ...prev, principal: e.target.value }));
						}}
					/>
				</label>
			</div>

			{selection.widgetId ? (
				<WidgetFrame
					key={`${selection.widgetId}:${selection.version}:${selection.principal}`}
					widgetId={selection.widgetId}
					version={selection.version}
					principal={selection.principal}
					displayName={selection.name}
					onReady={handleReady}
					onStateChange={handleState}
					onPresenceChange={handlePresence}
					onSend={handleSend}
					onErrorReport={handleError}
					onRevoked={handleRevoked}
				/>
			) : (
				<p data-testid="widget-empty">No widget selected.</p>
			)}

			<div
				data-testid="widget-telemetry"
				data-revoked={String(telemetry.revoked)}
				data-ready-ms={telemetry.readyMs}
				data-hydrated-ms={telemetry.hydratedMs}
				style={{ marginTop: "12px", fontSize: "12px" }}
			>
				<pre data-testid="widget-state-json">{telemetry.liveState ? JSON.stringify(telemetry.liveState) : "{}"}</pre>
				<pre data-testid="widget-presence-json">{JSON.stringify(telemetry.people)}</pre>
				<pre data-testid="widget-sends-json">{JSON.stringify(telemetry.sends)}</pre>
				<pre data-testid="widget-errors-json">{JSON.stringify(telemetry.errors)}</pre>
			</div>
		</section>
	);
}
