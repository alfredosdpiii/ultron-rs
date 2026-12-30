import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { readStoredBearerToken } from "../frame/model.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	type HarnessStreamMessage,
	type ToolDefinition,
	type TurnPart,
	type TurnTranscriptSnapshot,
	cancelHarnessTurn,
	compactHarness,
	connectHarnessWs,
	enqueueHarnessInput,
	fetchHarnessState,
	restartHarnessWorker,
	startHarnessTurn,
} from "./api.ts";

function initialSessionId(): string {
	if (typeof window === "undefined") return "default";
	return new URLSearchParams(window.location.search).get("sessionId") || "default";
}

function initialProviderUrl(): string {
	if (typeof window === "undefined") return "";
	return new URLSearchParams(window.location.search).get("providerUrl") || "";
}

function outcomeBadgeLabel(status: string): string {
	switch (status) {
		case "ambiguous_side_effect":
			return "AmbiguousSideEffect";
		case "cancelled":
			return "Cancelled";
		case "succeeded":
			return "Succeeded";
		case "denied":
			return "Denied";
		case "validation_failed":
			return "ValidationFailed";
		case "timed_out":
			return "TimedOut";
		default:
			return "Failed";
	}
}

export function HarnessView(): ReactNode {
	const [sessionId] = useState<string>(initialSessionId);
	const [providerUrl, setProviderUrl] = useState<string>(initialProviderUrl);
	const [prompt, setPrompt] = useState<string>("Run fixture turn");
	const [queueText, setQueueText] = useState<string>("");
	const [wsStatus, setWsStatus] = useState<"connecting" | "connected" | "closed">("connecting");
	const [snapshot, setSnapshot] = useState<TurnTranscriptSnapshot | null>(null);
	const [tools, setTools] = useState<readonly ToolDefinition[]>([]);
	const [error, setError] = useState<string | null>(null);

	const applyStreamMessage = (msg: HarnessStreamMessage): void => {
		switch (msg.event) {
			case "snapshot":
				setSnapshot(msg.snapshot);
				setTools(msg.tools);
				return;
			case "turn_started":
				setSnapshot((prev) =>
					prev
						? { ...prev, activeState: "streaming", activeTurnId: msg.turn_id, workerEpoch: msg.worker_epoch }
						: prev,
				);
				return;
			case "part":
				setSnapshot((prev) => (prev ? { ...prev, parts: [...prev.parts, msg.part] } : prev));
				return;
			case "turn_finished":
				setSnapshot((prev) =>
					prev
						? { ...prev, activeState: msg.state, activeTurnId: undefined, workerEpoch: msg.worker_epoch }
						: prev,
				);
				void fetchHarnessState(sessionId).then((res) => {
					setSnapshot(res.snapshot);
					setTools(res.tools);
				});
				return;
			case "worker_restarted":
				void fetchHarnessState(sessionId).then((res) => {
					setSnapshot(res.snapshot);
					setTools(res.tools);
				});
				return;
			case "queue_updated":
				setSnapshot((prev) => (prev ? { ...prev, queuedInputs: msg.queued_inputs } : prev));
				return;
			case "compacted":
				setSnapshot((prev) =>
					prev ? { ...prev, compactions: [...prev.compactions, msg.marker] } : prev,
				);
				return;
		}
	};

	useMountEffect(() => {
		focusRouteHeading();
		const token = readStoredBearerToken();
		void fetchHarnessState(sessionId, token)
			.then((res) => {
				setSnapshot(res.snapshot);
				setTools(res.tools);
			})
			.catch((err: unknown) => setError(err instanceof Error ? err.message : String(err)));

		return connectHarnessWs(sessionId, token, applyStreamMessage, setWsStatus);
	});

	const handleStart = async (): Promise<void> => {
		setError(null);
		try {
			await startHarnessTurn({ sessionId, providerUrl, prompt, asyncMode: true });
		} catch (err: unknown) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const handleCancel = async (): Promise<void> => {
		setError(null);
		try {
			const res = await cancelHarnessTurn({ sessionId });
			setSnapshot(res.snapshot);
		} catch (err: unknown) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const handleQueue = async (kind: "steering" | "follow_up"): Promise<void> => {
		if (!queueText.trim()) return;
		setError(null);
		try {
			const res = await enqueueHarnessInput({ sessionId, kind, text: queueText.trim() });
			setSnapshot(res.snapshot);
			setQueueText("");
		} catch (err: unknown) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const handleCompact = async (): Promise<void> => {
		setError(null);
		try {
			const res = await compactHarness({ sessionId, summary: "Manual compaction boundary" });
			setSnapshot(res.snapshot);
		} catch (err: unknown) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const handleRestartWorker = async (): Promise<void> => {
		setError(null);
		try {
			const res = await restartHarnessWorker({ sessionId });
			setSnapshot(res.snapshot);
		} catch (err: unknown) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const renderPart = (part: TurnPart, index: number): ReactNode => {
		switch (part.kind) {
			case "text_delta":
				return (
					<div key={`p-${index}`} data-testid="harness-text-part">
						{part.text}
					</div>
				);
			case "thinking_delta":
				return (
					<div key={`p-${index}`} data-testid="harness-thinking-part">
						<em>{part.text}</em>
					</div>
				);
			case "tool_call":
				return (
					<article key={`p-${index}`} className="roam-card" data-testid="harness-tool-call" data-call-id={part.call_id}>
						<strong>Tool Call: {part.tool_name}</strong> ({part.call_id})
						<pre>{JSON.stringify(part.arguments)}</pre>
					</article>
				);
			case "tool_result":
				return (
					<article
						key={`p-${index}`}
						className="roam-card"
						data-testid="harness-tool-result"
						data-call-id={part.call_id}
						data-outcome-status={part.outcome.status}
					>
						<strong>Tool Result: {part.tool_name}</strong>{" "}
						<span data-testid="harness-outcome-badge">{outcomeBadgeLabel(part.outcome.status)}</span>
						<pre>{JSON.stringify(part.outcome)}</pre>
					</article>
				);
			case "usage":
				return (
					<div key={`p-${index}`} data-testid="harness-usage-part">
						Usage: in={part.usage.inputTokens} out={part.usage.outputTokens}
					</div>
				);
			case "compaction":
				return (
					<div key={`p-${index}`} data-testid="harness-compaction-part">
						Compaction ({part.compacted_entry_count} entries): {part.summary}
					</div>
				);
			case "stop_reason":
				return (
					<div key={`p-${index}`} data-testid="harness-stop-part">
						Stop: {part.reason}
					</div>
				);
			case "error":
				return (
					<div key={`p-${index}`} role="alert" data-testid="harness-error-part">
						Error: {part.message}
					</div>
				);
			case "image_attachment":
				return (
					<div key={`p-${index}`} data-testid="harness-image-part">
						Image attachment
					</div>
				);
		}
	};

	return (
		<section className="roam-card" data-testid="harness-view" data-session-id={sessionId}>
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				B/harness — Durable TurnDriver
			</h1>

			<div data-testid="harness-status-bar">
				<span data-testid="harness-ws-status">WS: {wsStatus}</span>{" | "}
				<span data-testid="harness-worker-epoch">Epoch: {snapshot?.workerEpoch ?? 1}</span>{" | "}
				<span data-testid="harness-active-state">State: {snapshot?.activeState ?? "idle"}</span>{" | "}
				<span data-testid="harness-usage-summary">
					Tokens: in={snapshot?.usageTotal.inputTokens ?? 0} out={snapshot?.usageTotal.outputTokens ?? 0}
				</span>{" | "}
				<span data-testid="harness-post-cancel-rejected">
					PostCancelRejected: {snapshot?.postCancelWritesRejected ?? 0}
				</span>
			</div>

			{error ? (
				<p role="alert" data-testid="harness-error-banner">
					{error}
				</p>
			) : null}

			<div className="roam-actions">
				<input
					type="text"
					aria-label="Provider URL"
					data-testid="harness-provider-input"
					value={providerUrl}
					onChange={(e) => setProviderUrl(e.target.value)}
					placeholder="http://127.0.0.1:.../stream"
				/>
				<input
					type="text"
					aria-label="Prompt"
					data-testid="harness-prompt-input"
					value={prompt}
					onChange={(e) => setPrompt(e.target.value)}
				/>
				<Button className="roam-btn roam-btn-primary" data-testid="harness-start-btn" onClick={() => void handleStart()}>
					Start Turn
				</Button>
				<Button className="roam-btn" data-testid="harness-cancel-btn" onClick={() => void handleCancel()}>
					Cancel
				</Button>
				<Button className="roam-btn" data-testid="harness-compact-btn" onClick={() => void handleCompact()}>
					Compact
				</Button>
				<Button className="roam-btn" data-testid="harness-restart-worker-btn" onClick={() => void handleRestartWorker()}>
					Restart Worker
				</Button>
			</div>

			<div className="roam-actions">
				<input
					type="text"
					aria-label="Queue input"
					data-testid="harness-queue-input"
					value={queueText}
					onChange={(e) => setQueueText(e.target.value)}
					placeholder="Steering or follow-up message"
				/>
				<Button className="roam-btn" data-testid="harness-queue-steering-btn" onClick={() => void handleQueue("steering")}>
					Queue Steering
				</Button>
				<Button className="roam-btn" data-testid="harness-queue-followup-btn" onClick={() => void handleQueue("follow_up")}>
					Queue Follow-up
				</Button>
			</div>

			<div data-testid="harness-transcript">
				{(snapshot?.parts ?? []).map((p, idx) => renderPart(p, idx))}
			</div>

			<aside data-testid="harness-tools-list">
				<h2>thingTools ({tools.length})</h2>
				<ul>
					{tools.map((t) => (
						<li key={t.name}>
							{t.name} ({t.requiredRole})
						</li>
					))}
				</ul>
			</aside>
		</section>
	);
}
