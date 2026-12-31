import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import type { FirstRunEvent, FirstRunState } from "./model.ts";

export function readQueryParam(name: string): string {
	const search = globalThis.location?.search ?? "";
	return new URLSearchParams(search).get(name) ?? "";
}

export function WelcomeStepPanel(props: { readonly onDispatch: (event: FirstRunEvent) => void }): ReactNode {
	return (
		<div className="roam-admin-stack" data-testid="onboarding-welcome-step">
			<p>
				Welcome to Ultron Roam. Connect a provider, create your first project, and send a first message in one guided flow.
			</p>
			<div className="roam-actions">
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="onboarding-start-btn"
					onClick={() => props.onDispatch({ type: "START_TOUR" })}
				>
					Start setup
				</Button>
				<Button
					className="roam-btn"
					data-testid="onboarding-skip-btn"
					onClick={() => props.onDispatch({ type: "SKIP_TOUR" })}
				>
					Skip for now
				</Button>
			</div>
		</div>
	);
}

export type ProviderStepProps = {
	readonly state: FirstRunState;
	readonly providerCount: number;
	readonly busy: boolean;
	readonly error: string | null;
	readonly onDispatch: (event: FirstRunEvent) => void;
	readonly onConfigure: (input: { readonly endpoint: string; readonly apiKey: string; readonly label: string }) => Promise<void>;
	readonly onNavigate: (href: string) => void;
};

export function ProviderStepPanel(props: ProviderStepProps): ReactNode {
	const [form, setForm] = useState(() => ({
		endpoint: readQueryParam("providerUrl"),
		apiKey: "local-dev-key",
		label: "Local Provider",
	}));

	return (
		<div className="roam-admin-stack">
			<div className="roam-first-run-grid" data-testid="onboarding-provider-step">
				<div className="roam-first-run-panel">
					<h2>Choose a model provider</h2>
					{props.providerCount === 0 ? (
						<div className="roam-banner" role="status" data-testid="zero-provider-notice">
							No model providers are configured yet. Connect a local or remote provider below to continue.
						</div>
					) : null}
					{props.state.providerStatus === "offline" ? (
						<div className="roam-inline-error" role="alert" data-testid="provider-offline-notice">
							<p>{props.state.providerError ?? "Provider endpoint is offline."}</p>
							<Button
								className="roam-btn"
								data-testid="provider-retry-btn"
								onClick={() => props.onDispatch({ type: "RETRY_PROVIDER" })}
							>
								Retry provider
							</Button>
						</div>
					) : null}
					{props.state.popupDenied ? (
						<div className="roam-banner" role="status" data-testid="popup-denied-fallback">
							<span>Sign-in popup was blocked. Use inline API key or local endpoint setup below.</span>
							<Button
								className="roam-btn"
								data-testid="popup-fallback-dismiss-btn"
								onClick={() => props.onDispatch({ type: "CLEAR_POPUP_DENIED" })}
							>
								Use inline setup
							</Button>
						</div>
					) : null}
					{props.error ? (
						<div className="roam-inline-error" role="alert" data-testid="onboarding-error">
							{props.error}
						</div>
					) : null}
					<div className="roam-admin-stack">
						<label className="roam-field">
							<span>Provider label</span>
							<input
								type="text"
								data-testid="onboarding-provider-label"
								value={form.label}
								onChange={(e) => setForm((prev) => ({ ...prev, label: e.target.value }))}
							/>
						</label>
						<label className="roam-field">
							<span>API key or local token</span>
							<input
								type="password"
								data-testid="onboarding-provider-secret"
								value={form.apiKey}
								onChange={(e) => setForm((prev) => ({ ...prev, apiKey: e.target.value }))}
							/>
						</label>
						<label className="roam-field">
							<span>Local endpoint URL</span>
							<input
								type="text"
								data-testid="onboarding-provider-endpoint"
								placeholder="http://127.0.0.1:8080/stream"
								value={form.endpoint}
								onChange={(e) => setForm((prev) => ({ ...prev, endpoint: e.target.value }))}
							/>
						</label>
						<div className="roam-actions">
							<Button
								className="roam-btn roam-btn-primary"
								data-testid="onboarding-save-provider-btn"
								disabled={props.busy}
								onClick={() => void props.onConfigure(form)}
							>
								{props.busy ? "Saving..." : "Use local provider"}
							</Button>
							<Button
								className="roam-btn"
								data-testid="onboarding-skip-btn"
								onClick={() => props.onDispatch({ type: "SKIP_TOUR" })}
							>
								Skip for now
							</Button>
						</div>
					</div>
				</div>
				<aside className="roam-first-run-panel" data-testid="onboarding-global-settings-panel">
					<h3>Global Settings</h3>
					<p>Workspace defaults, sharing policies, and provider accounts stay synced in Global Settings.</p>
					<div className="roam-actions">
						<Button
							className="roam-btn"
							data-testid="onboarding-open-settings-btn"
							onClick={() => props.onNavigate("/settings")}
						>
							Open Global Settings
						</Button>
						<Button
							className="roam-btn"
							data-testid="onboarding-open-providers-btn"
							onClick={() => props.onNavigate("/providers")}
						>
							Manage Providers
						</Button>
					</div>
				</aside>
			</div>
		</div>
	);
}

export function ProjectStepPanel(props: {
	readonly state: FirstRunState;
	readonly busy: boolean;
	readonly error: string | null;
	readonly onCreateProject: (name: string) => Promise<void>;
	readonly onDispatch: (event: FirstRunEvent) => void;
}): ReactNode {
	const [projectName, setProjectName] = useState("Starter Project");

	return (
		<div className="roam-admin-stack" data-testid="onboarding-project-step">
			<h2>Create your first project</h2>
			<p>
				Provider ready: <strong>{props.state.selectedProviderId}</strong>
			</p>
			{props.error ? (
				<div className="roam-inline-error" role="alert" data-testid="onboarding-error">
					{props.error}
				</div>
			) : null}
			<label className="roam-field">
				<span>Project name</span>
				<input
					type="text"
					data-testid="onboarding-project-name"
					value={projectName}
					onChange={(e) => setProjectName(e.target.value)}
				/>
			</label>
			<div className="roam-actions">
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="onboarding-create-project-btn"
					disabled={props.busy}
					onClick={() => void props.onCreateProject(projectName)}
				>
					{props.busy ? "Creating..." : "Create project"}
				</Button>
				<Button
					className="roam-btn"
					data-testid="onboarding-skip-btn"
					onClick={() => props.onDispatch({ type: "SKIP_TOUR" })}
				>
					Skip for now
				</Button>
			</div>
		</div>
	);
}

export function SessionStepPanel(props: {
	readonly state: FirstRunState;
	readonly busy: boolean;
	readonly error: string | null;
	readonly onSendFirstMessage: (prompt: string) => Promise<void>;
	readonly onDispatch: (event: FirstRunEvent) => void;
}): ReactNode {
	const [promptText, setPromptText] = useState("Hello from first run");

	return (
		<div className="roam-admin-stack" data-testid="onboarding-session-step">
			<h2>Send your first message</h2>
			<p>
				Project: <strong>{props.state.projectName ?? props.state.projectId}</strong>
			</p>
			{props.error ? (
				<div className="roam-inline-error" role="alert" data-testid="onboarding-error">
					{props.error}
				</div>
			) : null}
			<label className="roam-field">
				<span>First prompt</span>
				<input
					type="text"
					data-testid="onboarding-first-prompt"
					value={promptText}
					onChange={(e) => setPromptText(e.target.value)}
				/>
			</label>
			<div className="roam-actions">
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="onboarding-send-message-btn"
					disabled={props.busy}
					onClick={() => void props.onSendFirstMessage(promptText)}
				>
					{props.busy ? "Sending..." : "Send first message"}
				</Button>
				<Button
					className="roam-btn"
					data-testid="onboarding-skip-btn"
					onClick={() => props.onDispatch({ type: "SKIP_TOUR" })}
				>
					Skip for now
				</Button>
			</div>
		</div>
	);
}

export function SkippedStepPanel(props: {
	readonly state: FirstRunState;
	readonly onDispatch: (event: FirstRunEvent) => void;
}): ReactNode {
	return (
		<div className="roam-admin-stack" data-testid="onboarding-skipped-step">
			<p>
				Setup paused at <strong>{props.state.resumeStep}</strong>. You can return anytime.
			</p>
			<div className="roam-actions">
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="onboarding-resume-btn"
					onClick={() => props.onDispatch({ type: "RESUME_TOUR" })}
				>
					Resume setup
				</Button>
			</div>
		</div>
	);
}

export function CompleteStepPanel(props: {
	readonly state: FirstRunState;
	readonly replyText: string;
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	return (
		<div className="roam-admin-stack" data-testid="onboarding-complete-step">
			<h2>Workspace ready</h2>
			<p data-testid="onboarding-complete-summary">
				Project <code>{props.state.projectId}</code> and session <code>{props.state.sessionId ?? "ready"}</code> are set up.
			</p>
			{props.replyText ? (
				<div className="roam-code-preview" data-testid="onboarding-reply-text">
					{props.replyText}
				</div>
			) : null}
			<div className="roam-actions">
				<Button className="roam-btn roam-btn-primary" onClick={() => props.onNavigate("/coding")}>
					Open Coding
				</Button>
				<Button className="roam-btn" onClick={() => props.onNavigate("/home")}>
					View Home Tiles
				</Button>
			</div>
		</div>
	);
}
