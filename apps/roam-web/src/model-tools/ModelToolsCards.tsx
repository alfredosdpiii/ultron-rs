import { Button } from "@base-ui/react/button";
import { type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { fetchAuthenticatedBlob } from "./api.ts";
import { type ClassificationAnswer, type ImageBlobRef, type ModelCallRecord, formatCostUsd } from "./model.ts";

type RenderedImageStats = {
	readonly width: number;
	readonly height: number;
	readonly renderMs: number;
};

export function DurableImageTile(props: {
	readonly blobRef: ImageBlobRef;
	readonly responseReceivedAt?: number;
}): ReactNode {
	const canvasRef = useRef<HTMLCanvasElement | null>(null);
	const [stats, setStats] = useState<RenderedImageStats | null>(null);

	useMountEffect(() => {
		let live = true;
		void fetchAuthenticatedBlob(props.blobRef.urlPath).then(async (blob) => {
			if (!live || !blob) return;
			const bitmap = await createImageBitmap(blob);
			try {
				if (!live || !canvasRef.current) return;
				canvasRef.current.width = bitmap.width;
				canvasRef.current.height = bitmap.height;
				const ctx = canvasRef.current.getContext("2d");
				if (ctx) ctx.drawImage(bitmap, 0, 0);
				const start = props.responseReceivedAt;
				const renderMs = start !== undefined ? Math.max(0, performance.now() - start) : 0;
				setStats({ width: bitmap.width, height: bitmap.height, renderMs });
			} finally {
				bitmap.close();
			}
		});
		return () => {
			live = false;
		};
	});

	return (
		<figure className="roam-card" data-testid="image-result-card" data-sha256={props.blobRef.sha256}>
			<canvas
				ref={canvasRef}
				aria-label={`Generated image ${props.blobRef.sha256.slice(0, 12)}`}
				data-testid="durable-image"
				data-width={stats ? String(stats.width) : undefined}
				data-height={stats ? String(stats.height) : undefined}
				data-render-ms={stats ? stats.renderMs.toFixed(2) : undefined}
				style={{ maxWidth: "100%", maxHeight: "320px", display: "block" }}
			/>
			<figcaption>
				<span data-testid="image-mime">{props.blobRef.mimeType}</span> ·{" "}
				<span data-testid="image-bytes">{props.blobRef.byteLen} bytes</span> ·{" "}
				<code data-testid="image-sha">{props.blobRef.sha256.slice(0, 16)}</code>
				{stats ? <span data-testid="image-render-ms"> · {stats.renderMs.toFixed(1)} ms</span> : null}
			</figcaption>
		</figure>
	);
}

function ClassifyOutcomeList(props: { readonly answers: readonly ClassificationAnswer[] }): ReactNode {
	return (
		<div data-testid="classify-result-card">
			{props.answers.map((ans) => (
				<div key={ans.questionId} data-testid="classify-answer">
					<span data-testid="classify-question-id">{ans.questionId}</span>:{" "}
					<strong data-testid="classify-label">{ans.label}</strong>{" "}
					<span data-testid="classify-confidence">({Math.round(ans.confidence * 100)}%)</span>
				</div>
			))}
		</div>
	);
}

export function ModelCallRecordCard(props: {
	readonly record: ModelCallRecord;
	readonly responseReceivedAt?: number;
	readonly onCancel: (callId: string) => void;
}): ReactNode {
	const rec = props.record;
	return (
		<article className="roam-card" data-testid="model-call-card" data-call-id={rec.callId} data-status={rec.status}>
			<header>
				<strong>{rec.callId}</strong> · <span>{rec.modelId}</span> ·{" "}
				<span data-testid="record-status">{rec.status}</span>
				{rec.status === "running" ? (
					<Button className="roam-btn" data-testid="cancel-call-btn" onClick={() => props.onCancel(rec.callId)}>
						Cancel
					</Button>
				) : null}
			</header>

			{rec.outcome?.kind === "image_gen" ? (
				<div data-testid="image-outcome">
					{rec.outcome.images.map((img) => (
						<DurableImageTile
							key={img.sha256}
							blobRef={img}
							responseReceivedAt={props.responseReceivedAt}
						/>
					))}
				</div>
			) : null}

			{rec.outcome?.kind === "classify" ? <ClassifyOutcomeList answers={rec.outcome.answers} /> : null}

			{rec.usage ? (
				<div data-testid="usage-cost-card">
					<span>Cost: {formatCostUsd(rec.usage.costUsdMicros)}</span> ·{" "}
					<span>Tokens: {rec.usage.inputTokens}/{rec.usage.outputTokens}</span> ·{" "}
					<span>Dispatches: {rec.dispatchCount}</span>
				</div>
			) : null}

			{rec.errorCode ? (
				<div role="alert" data-testid="error-card">
					<strong>{rec.errorCode}</strong>: {rec.errorMessage}
				</div>
			) : null}
		</article>
	);
}
