import { Button } from "@base-ui/react/button";
import type { CSSProperties, ReactNode } from "react";
import { type ChildHandle, formatElapsedMs, isTerminalState, summarizeInheritedPermissions } from "./model.ts";

const CARD_STYLE: CSSProperties = {
	padding: "0.75rem",
	marginBottom: "0.6rem",
	maxWidth: "100%",
	boxSizing: "border-box",
};
const HEADER_STYLE: CSSProperties = {
	display: "flex",
	justifyContent: "space-between",
	alignItems: "center",
	gap: "0.5rem",
	flexWrap: "wrap",
};
const BADGE_STYLE: CSSProperties = {
	fontSize: "0.78rem",
	padding: "0.15rem 0.45rem",
	borderRadius: "999px",
	border: "1px solid currentColor",
};
const META_STYLE: CSSProperties = { fontSize: "0.8rem", opacity: 0.85, display: "grid", gap: "0.2rem" };
const ACTIONS_STYLE: CSSProperties = { marginTop: "0.5rem", display: "flex", gap: "0.4rem", flexWrap: "wrap" };
const TASK_STYLE: CSSProperties = { margin: "0.4rem 0", wordBreak: "break-word" };

export function SubagentCard(props: {
	readonly child: ChildHandle;
	readonly nowMs: number;
	readonly terminalCount: number;
	readonly onOpenPane: (childId: string) => void;
	readonly onCancel: (childId: string) => void;
}): ReactNode {
	const { child, nowMs, terminalCount } = props;
	const elapsedMs = child.resultRef ? child.resultRef.elapsedMs : Math.max(0, nowMs - child.createdAtMs);
	const lineageSuffix = child.lineage.forkedFromEntryId ? ` · forked from ${child.lineage.forkedFromEntryId}` : "";

	return (
		<article
			className="roam-card"
			data-testid={`subagent-card-${child.childId}`}
			data-subagent-card="true"
			data-child-id={child.childId}
			data-state={child.state}
			data-terminal-transitions={String(terminalCount)}
			style={CARD_STYLE}
		>
			<div style={HEADER_STYLE}>
				<div>
					<strong>{child.name}</strong> <code>{child.childId}</code>
				</div>
				<span data-testid={`subagent-status-${child.childId}`} style={BADGE_STYLE}>
					{child.state} · {formatElapsedMs(elapsedMs)}
				</span>
			</div>

			<p style={TASK_STYLE} data-testid={`subagent-task-${child.childId}`}>
				{child.task}
			</p>

			<div style={META_STYLE}>
				<div data-testid={`subagent-lineage-${child.childId}`}>
					Lineage: depth {child.depth}/{child.maxDepth} · epoch {child.leaseEpoch}
					{lineageSuffix}
				</div>
				<div data-testid={`subagent-grants-${child.childId}`}>
					Permissions: {summarizeInheritedPermissions(child)}
				</div>
				<div data-testid={`subagent-cost-${child.childId}`}>{child.costNotice}</div>
				{child.resultRef ? (
					<div data-testid={`subagent-result-${child.childId}`}>Result: {child.resultRef.summary}</div>
				) : null}
			</div>

			<div className="roam-actions" style={ACTIONS_STYLE}>
				<Button className="roam-btn" data-testid={`subagent-open-${child.childId}`} onClick={() => props.onOpenPane(child.childId)}>
					Open pane
				</Button>
				{!isTerminalState(child.state) ? (
					<Button className="roam-btn" data-testid={`subagent-cancel-${child.childId}`} onClick={() => props.onCancel(child.childId)}>
						Cancel
					</Button>
				) : null}
			</div>
		</article>
	);
}
