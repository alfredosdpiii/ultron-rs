import { type ChangeEvent, type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	applySessionPluginChange,
	archiveSession,
	createSession,
	forkSession,
	listSessions,
	moveSession,
	openSessionWebSocket,
	removeSession,
	renameSession,
	type SessionRecord,
	type SessionWsEvent,
	submitSessionPrompt,
} from "./api.ts";
import { formatSubSummary, reduceWsEvent, setSubStatus, type SubMap, type SubState } from "./model.ts";

type RowProps = {
	readonly session: SessionRecord;
	readonly sub?: SubState;
	readonly onSelect: (id: string) => void;
	readonly onSubscribe: (id: string) => void;
	readonly onAction: (fn: () => Promise<unknown>, label: string) => void;
};

type RowAction = { readonly key: string; readonly label: string; readonly run: () => Promise<unknown> };

function buildRowActions(s: SessionRecord): readonly RowAction[] {
	return [
		{ key: "fork", label: "Fork", run: () => forkSession(s.id) },
		{ key: "rename", label: "Rename", run: () => renameSession(s.id, `${s.name} *`) },
		{ key: "archive", label: "Archive", run: () => archiveSession(s.id) },
		{ key: "private", label: "Private", run: () => moveSession(s.id, { isPrivate: true }) },
		{ key: "apply", label: "Apply", run: () => applySessionPluginChange(s.id) },
		{ key: "remove", label: "Remove", run: () => removeSession(s.id) },
	];
}

function SessionRowActions(props: { readonly session: SessionRecord; readonly onAction: RowProps["onAction"] }): ReactNode {
	return (
		<>
			{buildRowActions(props.session).map((act) => (
				<button
					key={act.key}
					type="button"
					data-testid={`session-${act.key}-${props.session.id}`}
					onClick={() => props.onAction(act.run, act.key)}
				>
					{act.label}
				</button>
			))}
		</>
	);
}

function SessionRow(props: RowProps): ReactNode {
	return (
		<li data-testid={`session-row-${props.session.id}`} data-session-id={props.session.id}>
			<button type="button" data-testid={`session-select-${props.session.id}`} onClick={() => props.onSelect(props.session.id)}>
				{props.session.name} ({props.session.placement.folderPath}) [{props.session.model ?? "default"}] branch={props.session.activeBranchId}
			</button>
			<span data-testid={`session-ws-status-${props.session.id}`}>{formatSubSummary(props.session.activeEpoch, props.sub)}</span>
			<button type="button" data-testid={`session-subscribe-${props.session.id}`} onClick={() => props.onSubscribe(props.session.id)}>
				Subscribe
			</button>
			<SessionRowActions session={props.session} onAction={props.onAction} />
		</li>
	);
}

type CreateFormProps = {
	readonly defaultProviderUrl: string;
	readonly count: number;
	readonly onCreated: (s: SessionRecord) => void;
	readonly onError: (msg: string) => void;
	readonly onProviderUrlChange: (url: string) => void;
};

type FormField = "name" | "folderPath" | "model" | "providerUrl";

const FORM_FIELDS: readonly { readonly field: FormField; readonly testId: string; readonly placeholder: string }[] = [
	{ field: "name", testId: "session-name-input", placeholder: "Session name" },
	{ field: "folderPath", testId: "session-folder-input", placeholder: "Folder path" },
	{ field: "model", testId: "session-model-input", placeholder: "Model" },
	{ field: "providerUrl", testId: "session-provider-url-input", placeholder: "Provider URL (optional)" },
];

function SessionCreateForm(props: CreateFormProps): ReactNode {
	const [form, setForm] = useState({
		name: "",
		folderPath: "/workspace/project",
		model: "claude-sonnet-4-5",
		providerUrl: props.defaultProviderUrl,
	});

	const onFieldChange = (field: FormField) => (e: ChangeEvent<HTMLInputElement>) => {
		const val = e.target.value;
		setForm((p) => ({ ...p, [field]: val }));
		if (field === "providerUrl") props.onProviderUrlChange(val);
	};

	const submit = () => {
		void createSession({
			name: form.name.trim() || `Session ${props.count + 1}`,
			folderPath: form.folderPath.trim() || ".",
			model: form.model.trim() || undefined,
		})
			.then((created) => {
				setForm((p) => ({ ...p, name: "" }));
				props.onCreated(created);
			})
			.catch((err) => props.onError(err instanceof Error ? err.message : String(err)));
	};

	return (
		<div data-testid="sessions-create-form">
			{FORM_FIELDS.map((spec) => (
				<input
					key={spec.field}
					data-testid={spec.testId}
					placeholder={spec.placeholder}
					value={form[spec.field]}
					onChange={onFieldChange(spec.field)}
				/>
			))}
			<button type="button" data-testid="session-create-btn" onClick={submit}>
				Create Session
			</button>
		</div>
	);
}

type ActivePanelProps = {
	readonly session: SessionRecord;
	readonly sub?: SubState;
	readonly providerUrl: string;
	readonly onStatus: (msg: string) => void;
	readonly onError: (msg: string) => void;
};

function SessionActivePanel(props: ActivePanelProps): ReactNode {
	const [prompt, setPrompt] = useState("");
	const send = () => {
		void submitSessionPrompt(props.session.id, {
			prompt: prompt.trim() || "Hello session",
			model: props.session.model,
			providerUrl: props.providerUrl.trim() || undefined,
		})
			.then((res) => {
				setPrompt("");
				props.onStatus(`turn ${res.turnId} (${res.status})`);
			})
			.catch((err) => props.onError(err instanceof Error ? err.message : String(err)));
	};
	return (
		<div data-testid="session-active-panel" data-active-session-id={props.session.id}>
			<input data-testid="session-prompt-input" placeholder="Send prompt" value={prompt} onChange={(e) => setPrompt(e.target.value)} />
			<button type="button" data-testid="session-submit-btn" onClick={send}>
				Send
			</button>
			<ol data-testid="session-history-list">
				{(props.sub?.entries ?? []).map((entry) => (
					<li key={entry.seq} data-testid={`session-entry-${entry.seq}`}>
						[{entry.role}] {entry.content}
					</li>
				))}
			</ol>
		</div>
	);
}

export function SessionsView(): ReactNode {
	const [sessions, setSessions] = useState<readonly SessionRecord[]>([]);
	const [selectedId, setSelectedId] = useState<string | null>(null);
	const [subs, setSubs] = useState<SubMap>({});
	const [statusMsg, setStatusMsg] = useState("");
	const [error, setError] = useState<string | null>(null);
	const providerUrlRef = useRef(new URLSearchParams(window.location.search).get("providerUrl") ?? "");
	const closeMapRef = useRef<Map<string, () => void>>(new Map());

	const refresh = async () => {
		try {
			const list = await listSessions();
			setSessions(list);
			setSelectedId((prev) => prev ?? list[0]?.id ?? null);
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		}
	};

	const subscribeSession = (sessionId: string) => {
		if (closeMapRef.current.has(sessionId)) return;
		const close = openSessionWebSocket(sessionId, {
			onStatus: (st) => setSubs((prev) => setSubStatus(prev, sessionId, st)),
			onEvent: (ev: SessionWsEvent) => {
				setSubs((prev) => reduceWsEvent(prev, sessionId, ev));
				if (ev.type === "session-updated") {
					setSessions((prev) => prev.map((s) => (s.id === ev.session.id ? ev.session : s)));
				}
				if (ev.type === "session-removed") {
					closeMapRef.current.get(sessionId)?.();
					closeMapRef.current.delete(sessionId);
					void refresh();
				}
			},
			onError: (err) => setError(err instanceof Error ? err.message : String(err)),
		});
		closeMapRef.current.set(sessionId, close);
	};

	const runAction = (fn: () => Promise<unknown>, label: string) => {
		setError(null);
		void fn()
			.then(() => {
				setStatusMsg(label);
				return refresh();
			})
			.catch((err) => setError(err instanceof Error ? err.message : String(err)));
	};

	useMountEffect(() => {
		focusRouteHeading();
		void refresh();
		return () => {
			for (const close of closeMapRef.current.values()) close();
			closeMapRef.current.clear();
		};
	});

	const activeSession = sessions.find((s) => s.id === selectedId) ?? null;

	return (
		<section className="roam-card" data-testid="sessions-view">
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Sessions
			</h1>
			{error ? <p data-testid="sessions-error">{error}</p> : null}
			{statusMsg ? <p data-testid="sessions-status">{statusMsg}</p> : null}
			<SessionCreateForm
				defaultProviderUrl={providerUrlRef.current}
				count={sessions.length}
				onProviderUrlChange={(u) => {
					providerUrlRef.current = u;
				}}
				onError={setError}
				onCreated={(created) => {
					setSessions((prev) => [created, ...prev]);
					setSelectedId(created.id);
					subscribeSession(created.id);
					setStatusMsg(`created ${created.id}`);
				}}
			/>
			<ul data-testid="sessions-list">
				{sessions.map((s) => (
					<SessionRow
						key={s.id}
						session={s}
						sub={subs[s.id]}
						onSelect={setSelectedId}
						onSubscribe={subscribeSession}
						onAction={runAction}
					/>
				))}
			</ul>
			{activeSession ? (
				<SessionActivePanel
					session={activeSession}
					sub={subs[activeSession.id]}
					providerUrl={providerUrlRef.current}
					onStatus={setStatusMsg}
					onError={setError}
				/>
			) : null}
		</section>
	);
}
