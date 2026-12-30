import { Button } from "@base-ui/react/button";
import { type CSSProperties, type ReactNode, useMemo } from "react";
import { type DocumentRole, type MarkdownRevision, diffRevisions } from "./model.ts";

const CARD_STYLE: CSSProperties = {
	padding: "0.6rem",
	borderRadius: "6px",
	border: "1px solid var(--roam-border, #333)",
	marginTop: "0.5rem",
};

const PILL_ROW_STYLE: CSSProperties = {
	display: "flex",
	flexWrap: "wrap",
	gap: "0.35rem",
	alignItems: "center",
};

const PILL_STYLE: CSSProperties = {
	padding: "0.15rem 0.5rem",
	borderRadius: "999px",
	fontSize: "0.8rem",
	border: "1px solid var(--roam-border, #444)",
};

export function MarkdownHistoryDrawer(props: {
	readonly revisions: readonly MarkdownRevision[];
	readonly currentText: string;
	readonly compareRev: number;
	readonly role: DocumentRole;
	readonly onCompare: (rev: number) => void;
	readonly onRestore: (rev: number) => void;
}): ReactNode {
	const effectiveRev = props.compareRev <= props.revisions.length ? props.compareRev : 1;
	const target = props.revisions.find((r) => r.rev === effectiveRev) ?? props.revisions[0];
	const diffText = useMemo(() => {
		if (!target) return "";
		return diffRevisions(target.text, props.currentText)
			.map((line) => `${line.kind === "add" ? "+" : line.kind === "remove" ? "-" : " "} ${line.text}`)
			.join("\n");
	}, [target, props.currentText]);

	return (
		<div style={CARD_STYLE} data-testid="markdown-history-drawer">
			<h2>Revision History (Monotonic)</h2>
			<div style={PILL_ROW_STYLE}>
				{props.revisions.map((rev) => (
					<div key={rev.rev} style={PILL_STYLE} data-testid={`history-rev-${rev.rev}`}>
						<strong>r{rev.rev}</strong> {rev.summary}{" "}
						<Button className="roam-btn" data-testid={`compare-rev-${rev.rev}`} onClick={() => props.onCompare(rev.rev)}>
							Compare
						</Button>{" "}
						<Button
							className="roam-btn"
							data-testid={`restore-rev-${rev.rev}`}
							disabled={props.role === "readonly"}
							onClick={() => props.onRestore(rev.rev)}
						>
							Restore
						</Button>
					</div>
				))}
			</div>
			<pre data-testid="markdown-diff-view">{diffText}</pre>
		</div>
	);
}
