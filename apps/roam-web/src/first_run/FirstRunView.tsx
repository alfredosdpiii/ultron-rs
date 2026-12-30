import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	configureLocalProvider,
	createTourProjectOnServer,
	ensureTourSession,
	loadFirstRunData,
	type LoadedFirstRunData,
	sendTourFirstMessage,
} from "./api.ts";
import {
	applyFirstRunEvent,
	createInitialFirstRunState,
	type FirstRunEvent,
	type FirstRunState,
	type OnboardingStep,
	readPersistedFirstRunState,
	reconcileFirstRunState,
	writePersistedFirstRunState,
} from "./model.ts";
import {
	CompleteStepPanel,
	ProjectStepPanel,
	ProviderStepPanel,
	readQueryParam,
	SessionStepPanel,
	SkippedStepPanel,
	WelcomeStepPanel,
} from "./StepPanels.tsx";

export type FirstRunViewProps = {
	readonly onNavigate: (href: string) => void;
	readonly embedded?: boolean;
};

type StepRenderCtx = {
	readonly state: FirstRunState;
	readonly providerCount: number;
	readonly busy: boolean;
	readonly error: string | null;
	readonly replyText: string;
	readonly onDispatch: (event: FirstRunEvent) => void;
	readonly onConfigureProvider: (input: { readonly endpoint: string; readonly apiKey: string; readonly label: string }) => Promise<void>;
	readonly onCreateProject: (name: string) => Promise<void>;
	readonly onSendFirstMessage: (prompt: string) => Promise<void>;
	readonly onNavigate: (href: string) => void;
};

const STEP_PANELS: Readonly<Record<OnboardingStep, (ctx: StepRenderCtx) => ReactNode>> = {
	welcome: (ctx) => <WelcomeStepPanel onDispatch={ctx.onDispatch} />,
	choose_provider: (ctx) => (
		<ProviderStepPanel
			state={ctx.state}
			providerCount={ctx.providerCount}
			busy={ctx.busy}
			error={ctx.error}
			onDispatch={ctx.onDispatch}
			onConfigure={ctx.onConfigureProvider}
			onNavigate={ctx.onNavigate}
		/>
	),
	create_project: (ctx) => (
		<ProjectStepPanel
			state={ctx.state}
			busy={ctx.busy}
			error={ctx.error}
			onCreateProject={ctx.onCreateProject}
			onDispatch={ctx.onDispatch}
		/>
	),
	first_session: (ctx) => (
		<SessionStepPanel
			state={ctx.state}
			busy={ctx.busy}
			error={ctx.error}
			onSendFirstMessage={ctx.onSendFirstMessage}
			onDispatch={ctx.onDispatch}
		/>
	),
	skipped: (ctx) => <SkippedStepPanel state={ctx.state} onDispatch={ctx.onDispatch} />,
	complete: (ctx) => <CompleteStepPanel state={ctx.state} replyText={ctx.replyText} onNavigate={ctx.onNavigate} />,
};

type ViewState = {
	readonly data: LoadedFirstRunData | null;
	readonly state: FirstRunState | null;
	readonly replyText: string;
	readonly busy: boolean;
	readonly error: string | null;
};

function InviteeBypassCard(props: { readonly onNavigate: (href: string) => void }): ReactNode {
	return (
		<section className="roam-card" data-testid="invitee-home-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Shared Workspace
			</h1>
			<p data-testid="invitee-welcome-copy">
				You are signed in as an invited member. Owner setup is skipped automatically.
			</p>
			<div className="roam-actions">
				<Button className="roam-btn roam-btn-primary" onClick={() => props.onNavigate("/home")}>
					Go to Home
				</Button>
				<Button className="roam-btn" onClick={() => props.onNavigate("/coding")}>
					Open Coding
				</Button>
			</div>
		</section>
	);
}

export function FirstRunView(props: FirstRunViewProps): ReactNode {
	const [view, setView] = useState<ViewState>({
		data: null,
		state: null,
		replyText: "",
		busy: false,
		error: null,
	});

	const commitState = (next: FirstRunState, patch: Partial<ViewState> = {}): void => {
		writePersistedFirstRunState(next);
		setView((prev) => ({ ...prev, ...patch, state: next }));
	};

	const reloadAndCommit = async (nextState: FirstRunState, extraPatch: Partial<ViewState> = {}): Promise<void> => {
		const reloaded = await loadFirstRunData();
		commitState(reconcileFirstRunState(nextState, reloaded.facts), {
			...extraPatch,
			data: reloaded,
			busy: false,
			error: null,
		});
	};

	const dispatch = (event: FirstRunEvent): void => {
		if (!view.state) return;
		commitState(applyFirstRunEvent(view.state, event));
	};

	useMountEffect(() => {
		if (!props.embedded) focusRouteHeading();
		void loadFirstRunData().then((loaded) => {
			const persisted = readPersistedFirstRunState();
			const next = persisted
				? reconcileFirstRunState(persisted, loaded.facts)
				: createInitialFirstRunState(loaded.facts);
			commitState(next, { data: loaded });
		});
	});

	if (!view.data || !view.state) {
		return (
			<section className="roam-card" data-testid="first-run-loading">
				<p>Loading workspace setup...</p>
			</section>
		);
	}

	const { data, state } = view;
	if (state.role === "invitee") {
		return <InviteeBypassCard onNavigate={props.onNavigate} />;
	}

	const onConfigureProvider = async (input: {
		readonly endpoint: string;
		readonly apiKey: string;
		readonly label: string;
	}): Promise<void> => {
		setView((prev) => ({ ...prev, busy: true, error: null }));
		const res = await configureLocalProvider({
			accountId: "local-stream",
			providerKind: "openai-compatible",
			label: input.label.trim() || "Local Provider",
			apiKey: input.apiKey.trim() || "local-dev-key",
			endpointUrl: input.endpoint.trim() || undefined,
		});
		if (!res.ok) {
			commitState(applyFirstRunEvent(state, { type: "PROVIDER_OFFLINE", error: res.message }), {
				busy: false,
				error: res.message,
			});
			return;
		}
		await reloadAndCommit(
			applyFirstRunEvent(state, { type: "SELECT_PROVIDER", providerId: res.accountId, modelId: res.modelId }),
		);
	};

	const onCreateProject = async (rawName: string): Promise<void> => {
		if (!data.things) return;
		setView((prev) => ({ ...prev, busy: true, error: null }));
		const existingId = state.projectId ?? data.facts.projectIds[0] ?? null;
		if (existingId) {
			commitState(
				applyFirstRunEvent(state, {
					type: "CREATE_PROJECT",
					projectId: existingId,
					projectName: state.projectName ?? rawName,
				}),
				{ busy: false },
			);
			return;
		}
		const res = await createTourProjectOnServer(rawName || "Starter Project", data.things.accessVersion);
		if (!res.ok) {
			setView((prev) => ({ ...prev, busy: false, error: res.message }));
			return;
		}
		await reloadAndCommit(
			applyFirstRunEvent(state, { type: "CREATE_PROJECT", projectId: res.id, projectName: res.name }),
		);
	};

	const onSendFirstMessage = async (rawPrompt: string): Promise<void> => {
		setView((prev) => ({ ...prev, busy: true, error: null }));
		try {
			const existingSessionId = state.sessionId ?? data.facts.sessionIds[0] ?? null;
			const session = await ensureTourSession(
				existingSessionId,
				state.projectName ?? "Starter Project",
				state.selectedModelId,
			);
			const withSent = applyFirstRunEvent(
				applyFirstRunEvent(state, { type: "CREATE_SESSION", sessionId: session.id }),
				{ type: "SEND_FIRST_MESSAGE" },
			);
			commitState(withSent, { busy: true });

			const reply = await sendTourFirstMessage(
				session.id,
				rawPrompt.trim() || "Hello from first run",
				state.selectedModelId,
				readQueryParam("providerUrl") || undefined,
			);
			await reloadAndCommit(applyFirstRunEvent(withSent, { type: "RECEIVE_REPLY" }), { replyText: reply });
		} catch (err) {
			setView((prev) => ({
				...prev,
				busy: false,
				error: err instanceof Error ? err.message : String(err),
			}));
		}
	};

	return (
		<section className="roam-card roam-first-run-card" data-testid="first-run-view" data-onboarding-step={state.step}>
			<div className="roam-first-run-header">
				{props.embedded ? (
					<h2>Owner Walkthrough</h2>
				) : (
					<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
						Owner Walkthrough
					</h1>
				)}
				<span className="roam-pill" data-testid="onboarding-step-badge">
					Step: {state.step}
				</span>
			</div>

			{state.staleNotice ? (
				<div className="roam-banner" role="status" data-testid="onboarding-stale-notice">
					{state.staleNotice}
				</div>
			) : null}

			{STEP_PANELS[state.step]({
				state,
				providerCount: data.facts.providerIds.length,
				busy: view.busy,
				error: view.error,
				replyText: view.replyText,
				onDispatch: dispatch,
				onConfigureProvider,
				onCreateProject,
				onSendFirstMessage,
				onNavigate: props.onNavigate,
			})}
		</section>
	);
}
