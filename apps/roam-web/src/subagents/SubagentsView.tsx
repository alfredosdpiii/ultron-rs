import { Button } from "@base-ui/react/button";
import { type CSSProperties, type ReactNode, useCallback, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import { SubagentCard } from "./SubagentCard.tsx";
import { SubagentsBar } from "./SubagentsBar.tsx";
import {
	cancelParentSubagents,
	cancelSubagent,
	getSubagentsStatus,
	listSubagents,
	startSubagent,
} from "./api.ts";
import {
	type ChildHandle,
	type SubagentsPaneState,
	applyChildStarted,
	applyChildrenSnapshot,
	createSubagentsState,
	formatElapsedMs,
	selectPane,
	summarizeInheritedPermissions,
} from "./model.ts";

const VIEW_STYLE: CSSProperties = { maxWidth: "100%", overflowX: "hidden", boxSizing: "border-box" };
const ROW_STYLE: CSSProperties = { display: "flex", justifyContent: "space-between", alignItems: "center", gap: "0.5rem", flexWrap: "wrap" };
const FORM_STYLE: CSSProperties = { display: "flex", gap: "0.4rem", flexWrap: "wrap", marginBottom: "0.75rem" };
const NAME_INPUT_STYLE: CSSProperties = { flex: "1 1 120px", minWidth: 0 };
const TASK_INPUT_STYLE: CSSProperties = { flex: "2 1 180px", minWidth: 0 };
const RESULT_STYLE: CSSProperties = { padding: "0.6rem" };

function readParentSessionId(): string {
	const fromQuery = new URLSearchParams(window.location.search).get("parentSessionId")?.trim();
	return fromQuery && fromQuery.length > 0 ? fromQuery : "main-session";
}

function ChildPaneDetail(props: {
	readonly child: ChildHandle;
	readonly nowMs: number;
	readonly onBack: () => void;
}): ReactNode {
	const { child, nowMs } = props;
	const elapsed = child.resultRef ? child.resultRef.elapsedMs : Math.max(0, nowMs - child.createdAtMs);
	return (
		<div data-testid="subagents-child-pane" data-child-id={child.childId}>
			<div style={ROW_STYLE}>
				<h2>{child.name}</h2>
				<Button className="roam-btn" data-testid="subagents-back-main-btn" onClick={props.onBack}>
					Back to Main
				</Button>
			</div>
			<p data-testid="child-pane-session">
				Child session: <code>{child.childSessionId}</code> · Parent: <code>{child.parentSessionId}</code>
			</p>
			<p data-testid="child-pane-state">
				State: <strong>{child.state}</strong> · Elapsed: {formatElapsedMs(elapsed)}
			</p>
			<p data-testid="child-pane-task">Task: {child.task}</p>
			<p data-testid="child-pane-grants">Permissions: {summarizeInheritedPermissions(child)}</p>
			<p data-testid="child-pane-cost">{child.costNotice}</p>
			{child.resultRef ? (
				<div data-testid="child-pane-result" className="roam-card" style={RESULT_STYLE}>
					Result ({child.resultRef.status}): {child.resultRef.summary}
				</div>
			) : null}
		</div>
	);
}

export function SubagentsView(): ReactNode {
	const [paneState, setPaneState] = useState<SubagentsPaneState>(() => createSubagentsState(readParentSessionId()));
	const [nameInput, setNameInput] = useState("");
	const [taskInput, setTaskInput] = useState("");
	const [errorMsg, setErrorMsg] = useState<string | null>(null);
	const [nowMs, setNowMs] = useState(() => Date.now());

	const refresh = useCallback(async (parentId: string): Promise<void> => {
		const [listRes, statusRes] = await Promise.all([listSubagents(parentId), getSubagentsStatus()]);
		if (!listRes.ok) {
			setErrorMsg(listRes.message);
			return;
		}
		if (!statusRes.ok) {
			setErrorMsg(statusRes.message);
			return;
		}
		setErrorMsg(null);
		setNowMs(Date.now());
		setPaneState((prev) => applyChildrenSnapshot(prev, listRes.data, statusRes.data));
	}, []);

	useMountEffect(() => {
		focusRouteHeading();
		void refresh(readParentSessionId());
	});

	const handleStart = async (): Promise<void> => {
		const name = nameInput.trim();
		const task = taskInput.trim();
		if (!name || !task) {
			setErrorMsg("Name and task are required.");
			return;
		}
		const res = await startSubagent({
			parentSessionId: paneState.parentSessionId,
			name,
			task,
			parentGrants: ["read", "search", "edit"],
			scopeGrants: ["read", "search"],
			forkedFromEntryId: "entry-main-head",
		});
		if (!res.ok) {
			setErrorMsg(res.message);
			return;
		}
		setNameInput("");
		setTaskInput("");
		setErrorMsg(null);
		setNowMs(Date.now());
		setPaneState((prev) => applyChildStarted(prev, res.data));
	};

	const handleCancelChild = async (childId: string): Promise<void> => {
		const res = await cancelSubagent(childId, "cancelled from subagents panel");
		if (!res.ok) {
			setErrorMsg(res.message);
			return;
		}
		await refresh(paneState.parentSessionId);
	};

	const handleCancelParent = async (): Promise<void> => {
		const res = await cancelParentSubagents(paneState.parentSessionId, "parent cancelled by user");
		if (!res.ok) {
			setErrorMsg(res.message);
			return;
		}
		await refresh(paneState.parentSessionId);
	};

	const activeChild =
		paneState.activePaneId === "main"
			? undefined
			: paneState.children.find((c) => c.childId === paneState.activePaneId);

	return (
		<section className="roam-card" data-testid="subagents-view" style={VIEW_STYLE}>
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Scoped Subagents
			</h1>

			<SubagentsBar
				state={paneState}
				onSelectPane={(id) => setPaneState((prev) => selectPane(prev, id))}
				onCancelParent={() => void handleCancelParent()}
			/>

			{errorMsg ? (
				<div className="roam-inline-error" role="alert" data-testid="subagents-error">
					{errorMsg}
				</div>
			) : null}

			{activeChild ? (
				<ChildPaneDetail
					child={activeChild}
					nowMs={nowMs}
					onBack={() => setPaneState((prev) => selectPane(prev, "main"))}
				/>
			) : (
				<div data-testid="subagents-main-pane">
					<div style={FORM_STYLE}>
						<input
							type="text"
							placeholder="Child name"
							aria-label="Child name"
							data-testid="subagent-name-input"
							value={nameInput}
							onChange={(e) => setNameInput(e.target.value)}
							style={NAME_INPUT_STYLE}
						/>
						<input
							type="text"
							placeholder="Scoped task"
							aria-label="Scoped task"
							data-testid="subagent-task-input"
							value={taskInput}
							onChange={(e) => setTaskInput(e.target.value)}
							style={TASK_INPUT_STYLE}
						/>
						<Button className="roam-btn roam-btn-primary" data-testid="subagent-start-btn" onClick={() => void handleStart()}>
							Start child
						</Button>
					</div>

					<div data-testid="subagents-card-list">
						{paneState.children.length === 0 ? (
							<p data-testid="subagents-empty">No scoped subagents started for {paneState.parentSessionId}.</p>
						) : (
							paneState.children.map((child) => (
								<SubagentCard
									key={child.childId}
									child={child}
									nowMs={nowMs}
									terminalCount={paneState.terminalTransitions[child.childId] ?? 0}
									onOpenPane={(id) => setPaneState((prev) => selectPane(prev, id))}
									onCancel={(id) => void handleCancelChild(id)}
								/>
							))
						)}
					</div>
				</div>
			)}
		</section>
	);
}
