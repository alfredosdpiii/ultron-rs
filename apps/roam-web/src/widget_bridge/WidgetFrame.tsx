import { type ReactNode, useCallback, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { type FrameStatus, WidgetFrameController } from "./controller.ts";
import {
	BRIDGE_CHANNEL,
	type DownloadPromptState,
	type ErrorReport,
	type PresentPerson,
	type WidgetState,
} from "./types.ts";

export type WidgetFrameProps = {
	readonly widgetId: string;
	readonly version: number;
	readonly principal?: string;
	readonly displayName?: string;
	readonly framerOrigin?: string;
	readonly onReady?: (info: { readonly frameId: string; readonly readyMs: number; readonly hydratedMs: number }) => void;
	readonly onStateChange?: (state: WidgetState) => void;
	readonly onPresenceChange?: (people: readonly PresentPerson[]) => void;
	readonly onSend?: (payload: { readonly id: string; readonly json: string }) => void;
	readonly onErrorReport?: (report: ErrorReport) => void;
	readonly onRevoked?: () => void;
};

export function WidgetFrame({
	widgetId,
	version,
	principal = "owner",
	displayName = "Owner",
	framerOrigin,
	onReady,
	onStateChange,
	onPresenceChange,
	onSend,
	onErrorReport,
	onRevoked,
}: WidgetFrameProps): ReactNode {
	const iframeRef = useRef<HTMLIFrameElement | null>(null);
	const controllerRef = useRef<WidgetFrameController | null>(null);
	const [loadUrl, setLoadUrl] = useState<string | null>(null);
	const [status, setStatus] = useState<FrameStatus>("loading");
	const [errorText, setErrorText] = useState<string | null>(null);
	const [downloadPrompt, setDownloadPrompt] = useState<DownloadPromptState | null>(null);

	useMountEffect(() => {
		const controller = new WidgetFrameController(
			{ widgetId, version, principal, displayName, framerOrigin },
			{
				getIframeWindow: () => iframeRef.current?.contentWindow,
				onLoadUrl: setLoadUrl,
				onStatus: (nextStatus, err) => {
					setStatus(nextStatus);
					setErrorText(err ?? null);
				},
				onDownloadPrompt: setDownloadPrompt,
				onReady,
				onStateChange,
				onPresenceChange,
				onSend,
				onErrorReport,
				onRevoked,
			},
		);
		controllerRef.current = controller;
		controller.start();
		return () => {
			controller.dispose();
			controllerRef.current = null;
		};
	});

	const confirmDownload = useCallback(() => {
		if (!downloadPrompt) return;
		const url = URL.createObjectURL(downloadPrompt.file);
		const anchor = document.createElement("a");
		anchor.href = url;
		anchor.download = downloadPrompt.name;
		anchor.style.display = "none";
		document.body.appendChild(anchor);
		anchor.click();
		anchor.remove();
		setTimeout(() => URL.revokeObjectURL(url), 1000);
		controllerRef.current?.post({
			channel: BRIDGE_CHANNEL,
			kind: "downloaded",
			id: downloadPrompt.id,
			ok: true,
			saved: true,
		});
		setDownloadPrompt(null);
	}, [downloadPrompt]);

	const cancelDownload = useCallback(() => {
		if (!downloadPrompt) return;
		controllerRef.current?.post({
			channel: BRIDGE_CHANNEL,
			kind: "downloaded",
			id: downloadPrompt.id,
			ok: true,
			saved: false,
		});
		setDownloadPrompt(null);
	}, [downloadPrompt]);

	return (
		<div className="roam-widget-frame-shell" data-testid="widget-frame-shell" data-widget-status={status}>
			{status === "revoked" ? (
				<div className="roam-error-card" role="alert" data-testid="widget-revoked">
					Read access to this widget was revoked.
				</div>
			) : null}
			{status === "error" && errorText ? (
				<div className="roam-error-card" role="alert" data-testid="widget-error-banner">
					{errorText}
				</div>
			) : null}
			{loadUrl && status !== "revoked" ? (
				<iframe
					ref={iframeRef}
					title={`Widget ${widgetId} v${version}`}
					src={loadUrl}
					sandbox="allow-scripts allow-modals"
					data-testid="widget-sandbox-iframe"
					style={{ width: "100%", minHeight: "360px", border: "1px solid var(--border, #333)", borderRadius: "6px" }}
				/>
			) : null}
			{downloadPrompt ? (
				<div className="roam-card" role="dialog" aria-modal="true" data-testid="widget-download-dialog">
					<h3>Save this file?</h3>
					<p data-testid="widget-download-filename">
						{downloadPrompt.name} ({downloadPrompt.bytes} bytes)
					</p>
					<div className="roam-actions">
						<button type="button" className="roam-btn" data-testid="widget-download-confirm" onClick={confirmDownload}>
							Save
						</button>
						<button type="button" className="roam-btn" data-testid="widget-download-cancel" onClick={cancelDownload}>
							Cancel
						</button>
					</div>
				</div>
			) : null}
		</div>
	);
}
