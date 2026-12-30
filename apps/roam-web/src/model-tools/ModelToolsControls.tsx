import { Button } from "@base-ui/react/button";
import type { ReactNode } from "react";
import { type ModelEndpointSpec, formatCostUsd } from "./model.ts";

export type ModelToolsControlsProps = {
	readonly imageModels: readonly ModelEndpointSpec[];
	readonly classifyModels: readonly ModelEndpointSpec[];
	readonly activeImage?: ModelEndpointSpec;
	readonly activeClassify?: ModelEndpointSpec;
	readonly prompt: string;
	readonly consentAccepted: boolean;
	readonly errorBanner: string | null;
	readonly onToggleConsent: (accepted: boolean) => void;
	readonly onSelectImageModel: (modelId: string) => void;
	readonly onSelectClassifyModel: (modelId: string) => void;
	readonly onPromptChange: (prompt: string) => void;
	readonly onRunImageGen: () => void;
	readonly onRunClassify: () => void;
};

export function ModelToolsControls(props: ModelToolsControlsProps): ReactNode {
	const imgCost = props.activeImage ? formatCostUsd(props.activeImage.estimatedCostUsdMicros) : "$0.00";
	const clsCost = props.activeClassify ? formatCostUsd(props.activeClassify.estimatedCostUsdMicros) : "$0.00";
	return (
		<section className="roam-card">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Model Tools
			</h1>

			<div data-testid="cost-consent-notice">
				<label>
					<input
						type="checkbox"
						data-testid="cost-consent-checkbox"
						checked={props.consentAccepted}
						onChange={(e) => props.onToggleConsent(e.target.checked)}
					/>{" "}
					I explicitly consent to billable model tool charges (image: {imgCost}, classify: {clsCost})
				</label>
			</div>

			<div data-testid="image-model-picker">
				<label htmlFor="image-model-select">Image model</label>
				<select
					id="image-model-select"
					data-testid="image-model-select"
					value={props.activeImage?.modelId ?? ""}
					onChange={(e) => props.onSelectImageModel(e.target.value)}
				>
					{props.imageModels.map((m) => (
						<option key={m.modelId} value={m.modelId}>
							{m.displayName} ({formatCostUsd(m.estimatedCostUsdMicros)})
						</option>
					))}
				</select>
				<input
					type="text"
					data-testid="image-prompt-input"
					value={props.prompt}
					onChange={(e) => props.onPromptChange(e.target.value)}
				/>
				<Button className="roam-btn roam-btn-primary" data-testid="run-image-gen-btn" onClick={props.onRunImageGen}>
					Generate image
				</Button>
			</div>

			<div data-testid="classify-model-picker">
				<label htmlFor="classify-model-select">Classifier model</label>
				<select
					id="classify-model-select"
					data-testid="classify-model-select"
					value={props.activeClassify?.modelId ?? ""}
					onChange={(e) => props.onSelectClassifyModel(e.target.value)}
				>
					{props.classifyModels.map((m) => (
						<option key={m.modelId} value={m.modelId}>
							{m.displayName} ({formatCostUsd(m.estimatedCostUsdMicros)})
						</option>
					))}
				</select>
				<Button className="roam-btn" data-testid="run-classify-btn" onClick={props.onRunClassify}>
					Classify
				</Button>
			</div>

			{props.errorBanner ? (
				<div role="alert" data-testid="model-tools-error">
					{props.errorBanner}
				</div>
			) : null}
		</section>
	);
}
