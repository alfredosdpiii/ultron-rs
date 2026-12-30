import { Button } from "@base-ui/react/button";
import type { CSSProperties, ReactNode } from "react";
import type { SubagentsPaneState } from "./model.ts";

const BAR_STYLE: CSSProperties = {
	display: "flex",
	alignItems: "center",
	justifyContent: "space-between",
	gap: "0.4rem",
	flexWrap: "wrap",
	padding: "0.5rem",
	borderBottom: "1px solid rgba(128,128,128,0.25)",
	marginBottom: "0.75rem",
	maxWidth: "100%",
	boxSizing: "border-box",
};
const TABS_STYLE: CSSProperties = { display: "flex", gap: "0.35rem", flexWrap: "wrap", maxWidth: "100%" };
const RIGHT_STYLE: CSSProperties = { display: "flex", alignItems: "center", gap: "0.5rem", flexWrap: "wrap" };
const STATUS_STYLE: CSSProperties = { fontSize: "0.8rem" };

export function SubagentsBar(props: {
	readonly state: SubagentsPaneState;
	readonly onSelectPane: (paneId: "main" | string) => void;
	readonly onCancelParent: () => void;
}): ReactNode {
	const { state } = props;
	return (
		<div data-testid="subagents-bar" style={BAR_STYLE}>
			<div role="tablist" aria-label="Agent conversation panes" style={TABS_STYLE}>
				<Button
					className="roam-btn"
					role="tab"
					aria-selected={state.activePaneId === "main"}
					data-testid="pane-tab-main"
					onClick={() => props.onSelectPane("main")}
				>
					Main ({state.children.length})
				</Button>
				{state.children.map((child) => (
					<Button
						key={child.childId}
						className="roam-btn"
						role="tab"
						aria-selected={state.activePaneId === child.childId}
						data-testid={`pane-tab-${child.childId}`}
						onClick={() => props.onSelectPane(child.childId)}
					>
						{child.name} [{child.state}]
					</Button>
				))}
			</div>
			<div style={RIGHT_STYLE}>
				<span
					data-testid="subagents-orphan-status"
					data-active-running={String(state.status.activeRunning)}
					data-orphan-running={String(state.status.orphanRunning)}
					style={STATUS_STYLE}
				>
					running: {state.status.activeRunning} · orphans: {state.status.orphanRunning}
				</span>
				<Button className="roam-btn" data-testid="subagents-cancel-parent-btn" onClick={props.onCancelParent}>
					Cancel parent
				</Button>
			</div>
		</div>
	);
}
