import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	cancelModelCallApi,
	fetchEligibleModels,
	fetchModelCallRecords,
	invokeClassifyApi,
	invokeImageGenApi,
} from "./api.ts";
import { ModelCallRecordCard } from "./ModelToolsCards.tsx";
import { ModelToolsControls } from "./ModelToolsControls.tsx";
import { type ModelCallRecord, type ModelEndpointSpec, filterModelsByCapability } from "./model.ts";

type ViewState = {
	readonly models: readonly ModelEndpointSpec[];
	readonly records: readonly ModelCallRecord[];
	readonly selectedImageModel: string;
	readonly selectedClassifyModel: string;
	readonly prompt: string;
	readonly consentAccepted: boolean;
	readonly errorBanner: string | null;
	readonly responseTimes: Readonly<Record<string, number>>;
};

const INITIAL_STATE: ViewState = {
	models: [],
	records: [],
	selectedImageModel: "",
	selectedClassifyModel: "",
	prompt: "lighthouse at dusk",
	consentAccepted: false,
	errorBanner: null,
	responseTimes: {},
};

export function ModelToolsView(): ReactNode {
	const [state, setState] = useState<ViewState>(INITIAL_STATE);

	useMountEffect(() => {
		focusRouteHeading();
		void Promise.all([fetchEligibleModels(undefined, false), fetchModelCallRecords()]).then(([mRes, rRes]) => {
			setState((prev) => ({
				...prev,
				models: mRes.ok ? mRes.data.models : prev.models,
				records: rRes.ok ? rRes.data.records : prev.records,
			}));
		});
	});

	const imageModels = filterModelsByCapability(state.models, "image_gen");
	const classifyModels = filterModelsByCapability(state.models, "classify");
	const activeImage = imageModels.find((m) => m.modelId === state.selectedImageModel) ?? imageModels[0];
	const activeClassify = classifyModels.find((m) => m.modelId === state.selectedClassifyModel) ?? classifyModels[0];

	async function runImageGen(): Promise<void> {
		setState((prev) => ({ ...prev, errorBanner: null }));
		const res = await invokeImageGenApi({
			callId: `web-img-${Date.now()}`,
			accountId: "browser-owner",
			modelId: activeImage?.modelId ?? "",
			prompt: state.prompt,
			costConsent: {
				accepted: state.consentAccepted,
				maxCostUsdMicros: activeImage?.estimatedCostUsdMicros,
				acceptedBy: "browser-owner",
			},
		});
		if (!res.ok) {
			setState((prev) => ({ ...prev, errorBanner: `${res.error}: ${res.message}` }));
			return;
		}
		const recvAt = performance.now();
		setState((prev) => ({
			...prev,
			responseTimes: { ...prev.responseTimes, [res.data.record.callId]: recvAt },
			records: [res.data.record, ...prev.records.filter((r) => r.callId !== res.data.record.callId)],
		}));
	}

	async function runClassify(): Promise<void> {
		setState((prev) => ({ ...prev, errorBanner: null }));
		const res = await invokeClassifyApi({
			callId: `web-cls-${Date.now()}`,
			accountId: "browser-owner",
			modelId: activeClassify?.modelId ?? "",
			state: { prompt: state.prompt },
			questions: [{ id: "urgency", instructions: "Classify urgency", allowedLabels: ["low", "high"] }],
			costConsent: {
				accepted: state.consentAccepted,
				maxCostUsdMicros: activeClassify?.estimatedCostUsdMicros,
				acceptedBy: "browser-owner",
			},
		});
		if (!res.ok) {
			setState((prev) => ({ ...prev, errorBanner: `${res.error}: ${res.message}` }));
			return;
		}
		setState((prev) => ({
			...prev,
			records: [res.data.record, ...prev.records.filter((r) => r.callId !== res.data.record.callId)],
		}));
	}

	async function handleCancel(callId: string): Promise<void> {
		const res = await cancelModelCallApi(callId);
		if (!res.ok) return;
		setState((prev) => ({
			...prev,
			records: prev.records.map((r) => (r.callId === callId ? res.data.record : r)),
		}));
	}

	return (
		<main className="roam-main" data-testid="model-tools-view">
			<ModelToolsControls
				imageModels={imageModels}
				classifyModels={classifyModels}
				activeImage={activeImage}
				activeClassify={activeClassify}
				prompt={state.prompt}
				consentAccepted={state.consentAccepted}
				errorBanner={state.errorBanner}
				onToggleConsent={(accepted) => setState((prev) => ({ ...prev, consentAccepted: accepted }))}
				onSelectImageModel={(id) => setState((prev) => ({ ...prev, selectedImageModel: id }))}
				onSelectClassifyModel={(id) => setState((prev) => ({ ...prev, selectedClassifyModel: id }))}
				onPromptChange={(prompt) => setState((prev) => ({ ...prev, prompt }))}
				onRunImageGen={() => void runImageGen()}
				onRunClassify={() => void runClassify()}
			/>
			<section data-testid="model-call-records">
				{state.records.map((rec) => (
					<ModelCallRecordCard
						key={rec.callId}
						record={rec}
						responseReceivedAt={state.responseTimes[rec.callId]}
						onCancel={(id) => void handleCancel(id)}
					/>
				))}
			</section>
		</main>
	);
}
