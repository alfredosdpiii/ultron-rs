import { Button } from "@base-ui/react/button";
import { type DragEvent, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type ReactNode, useRef, useState } from "react";
import {
	type DropZone,
	type LayoutState,
	type PaneAxis,
	type PaneChip,
	type PaneLeaf,
	type PaneNode,
	type PaneSplit,
	collectLeaves,
	findLeaf,
} from "./tree.ts";

export type PaneDragPayload = {
	readonly fromPaneId: string;
	readonly chipId: string;
};

export type PaneLayoutViewProps = {
	readonly layout: LayoutState;
	readonly isPhone: boolean;
	readonly onSplit: (paneId: string, axis: PaneAxis) => void;
	readonly onSelectChip: (paneId: string, chipId: string) => void;
	readonly onCloseChip: (paneId: string, chipId: string) => void;
	readonly onClosePane: (paneId: string) => void;
	readonly onFocusPane: (paneId: string) => void;
	readonly onMoveChip: (fromPaneId: string, chipId: string, toPaneId: string, zone: DropZone) => void;
	readonly onResizeSplit: (splitId: string, ratioBp: number, containerPx: number) => void;
	readonly onToggleZoom: (paneId: string) => void;
	readonly onPhoneBack: () => void;
	readonly onKeyCommand: (key: string, shift: boolean) => void;
	readonly renderChipContent: (pane: PaneLeaf, chip: PaneChip) => ReactNode;
};

const DRAG_MIME = "application/x-roam-pane-chip";

type DragParseResult =
	| { readonly kind: "ok"; readonly payload: PaneDragPayload }
	| { readonly kind: "invalid" };

function parseDragPayload(e: DragEvent): DragParseResult {
	const raw = e.dataTransfer.getData(DRAG_MIME) || e.dataTransfer.getData("text/plain");
	if (!raw) return { kind: "invalid" };
	try {
		const parsed = JSON.parse(raw) as Partial<PaneDragPayload>;
		if (typeof parsed.fromPaneId === "string" && typeof parsed.chipId === "string") {
			return { kind: "ok", payload: { fromPaneId: parsed.fromPaneId, chipId: parsed.chipId } };
		}
		return { kind: "invalid" };
	} catch {
		return { kind: "invalid" };
	}
}

type ChipTabProps = {
	readonly paneId: string;
	readonly chip: PaneChip;
	readonly active: boolean;
	readonly onSelect: () => void;
	readonly onClose: () => void;
};

function PaneChipTab(p: ChipTabProps): ReactNode {
	const onDragStart = (e: DragEvent<HTMLDivElement>): void => {
		const payload = JSON.stringify({ fromPaneId: p.paneId, chipId: p.chip.id });
		e.dataTransfer.setData(DRAG_MIME, payload);
		e.dataTransfer.setData("text/plain", payload);
		e.dataTransfer.effectAllowed = "move";
	};

	return (
		<div
			className={p.active ? "roam-pane-chip roam-pane-chip-active" : "roam-pane-chip"}
			data-testid={`pane-chip-${p.chip.id}`}
			data-pane-id={p.paneId}
			data-chip-id={p.chip.id}
			data-active={p.active ? "true" : "false"}
			draggable
			onDragStart={onDragStart}
		>
			<button
				type="button"
				className="roam-pane-chip-btn"
				data-testid={`pane-chip-select-${p.chip.id}`}
				aria-pressed={p.active}
				onClick={p.onSelect}
			>
				<span>{p.chip.title}</span>
				{p.chip.badge ? <span className="roam-pane-chip-badge">{p.chip.badge}</span> : null}
			</button>
			{p.chip.closable ? (
				<button
					type="button"
					className="roam-pane-chip-close"
					aria-label={`Close ${p.chip.title}`}
					data-testid={`pane-chip-close-${p.chip.id}`}
					onClick={(e) => {
						e.stopPropagation();
						p.onClose();
					}}
				>
					×
				</button>
			) : null}
		</div>
	);
}

type LeafCardProps = {
	readonly leaf: PaneLeaf;
	readonly focused: boolean;
	readonly zoomed: boolean;
	readonly canClosePane: boolean;
	readonly props: PaneLayoutViewProps;
};

function PaneLeafCard(p: LeafCardProps): ReactNode {
	const [dragOver, setDragOver] = useState(false);
	const activeChip = p.leaf.chips.find((c) => c.id === p.leaf.activeChipId) ?? p.leaf.chips[0] ?? null;

	const handleDrop = (e: DragEvent<HTMLElement>): void => {
		e.preventDefault();
		setDragOver(false);
		const parsed = parseDragPayload(e);
		if (parsed.kind === "ok") {
			p.props.onMoveChip(parsed.payload.fromPaneId, parsed.payload.chipId, p.leaf.id, "center");
		}
	};

	return (
		<section
			className={`roam-pane-leaf${p.focused ? " roam-pane-leaf-focused" : ""}${dragOver ? " roam-pane-leaf-drop" : ""}`}
			data-testid={`pane-leaf-${p.leaf.id}`}
			data-pane-leaf="true"
			data-pane-id={p.leaf.id}
			data-focused={p.focused ? "true" : "false"}
			tabIndex={0}
			onMouseDown={() => p.props.onFocusPane(p.leaf.id)}
			onFocus={() => p.props.onFocusPane(p.leaf.id)}
			onDragOver={(e) => {
				e.preventDefault();
				e.dataTransfer.dropEffect = "move";
				if (!dragOver) setDragOver(true);
			}}
			onDragLeave={() => setDragOver(false)}
			onDrop={handleDrop}
		>
			<header className="roam-pane-header">
				<div className="roam-pane-chips" role="tablist" aria-label={`Tabs in ${p.leaf.id}`}>
					{p.leaf.chips.map((chip) => (
						<PaneChipTab
							key={chip.id}
							paneId={p.leaf.id}
							chip={chip}
							active={chip.id === activeChip?.id}
							onSelect={() => p.props.onSelectChip(p.leaf.id, chip.id)}
							onClose={() => p.props.onCloseChip(p.leaf.id, chip.id)}
						/>
					))}
				</div>
				<div className="roam-pane-actions">
					<Button
						className="roam-btn roam-pane-action-btn"
						data-testid={`pane-split-h-${p.leaf.id}`}
						title="Split right"
						onClick={() => p.props.onSplit(p.leaf.id, "horizontal")}
					>
						Split H
					</Button>
					<Button
						className="roam-btn roam-pane-action-btn"
						data-testid={`pane-split-v-${p.leaf.id}`}
						title="Split down"
						onClick={() => p.props.onSplit(p.leaf.id, "vertical")}
					>
						Split V
					</Button>
					<Button
						className="roam-btn roam-pane-action-btn"
						data-testid={`pane-zoom-${p.leaf.id}`}
						title={p.zoomed ? "Restore panes" : "Zoom pane"}
						onClick={() => p.props.onToggleZoom(p.leaf.id)}
					>
						{p.zoomed ? "Unzoom" : "Zoom"}
					</Button>
					{p.canClosePane ? (
						<Button
							className="roam-btn roam-pane-action-btn"
							data-testid={`pane-close-${p.leaf.id}`}
							title="Close pane"
							onClick={() => p.props.onClosePane(p.leaf.id)}
						>
							Close
						</Button>
					) : null}
				</div>
			</header>
			<div className="roam-pane-body" data-testid={`pane-body-${p.leaf.id}`}>
				{activeChip ? p.props.renderChipContent(p.leaf, activeChip) : <p className="roam-muted">Empty pane</p>}
			</div>
		</section>
	);
}

type SplitNodeProps = {
	readonly split: PaneSplit;
	readonly leafCount: number;
	readonly props: PaneLayoutViewProps;
};

function attachDividerDrag(
	el: HTMLDivElement,
	split: PaneSplit,
	rafRef: { current: number | null },
	onResize: (splitId: string, ratioBp: number, containerPx: number) => void,
): void {
	const isHoriz = split.axis === "horizontal";
	const rect = el.getBoundingClientRect();
	const size = isHoriz ? rect.width : rect.height;
	const origin = isHoriz ? rect.left : rect.top;

	const onMove = (ev: PointerEvent): void => {
		const pos = (isHoriz ? ev.clientX : ev.clientY) - origin;
		const ratioBp = Math.round((pos / Math.max(1, size)) * 10000);
		if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
		rafRef.current = requestAnimationFrame(() => {
			rafRef.current = null;
			onResize(split.id, ratioBp, size);
		});
	};
	const onUp = (): void => {
		window.removeEventListener("pointermove", onMove);
		window.removeEventListener("pointerup", onUp);
		if (rafRef.current !== null) {
			cancelAnimationFrame(rafRef.current);
			rafRef.current = null;
		}
	};
	window.addEventListener("pointermove", onMove);
	window.addEventListener("pointerup", onUp);
}

function PaneSplitNode(p: SplitNodeProps): ReactNode {
	const containerRef = useRef<HTMLDivElement | null>(null);
	const rafRef = useRef<number | null>(null);
	const isHoriz = p.split.axis === "horizontal";

	const startResize = (e: ReactPointerEvent<HTMLDivElement>): void => {
		e.preventDefault();
		if (!containerRef.current) return;
		e.currentTarget.setPointerCapture(e.pointerId);
		attachDividerDrag(containerRef.current, p.split, rafRef, p.props.onResizeSplit);
	};

	const firstPct = `${(p.split.ratioBp / 100).toFixed(2)}%`;
	const secondPct = `${((10000 - p.split.ratioBp) / 100).toFixed(2)}%`;

	return (
		<div
			ref={containerRef}
			className={isHoriz ? "roam-pane-split roam-pane-split-h" : "roam-pane-split roam-pane-split-v"}
			data-testid={`pane-split-${p.split.id}`}
			data-axis={p.split.axis}
			data-ratio-bp={p.split.ratioBp}
		>
			<div className="roam-pane-branch" style={{ flexBasis: firstPct }}>
				<PaneNodeBranch node={p.split.first} leafCount={p.leafCount} props={p.props} />
			</div>
			<div
				className={isHoriz ? "roam-pane-divider roam-pane-divider-h" : "roam-pane-divider roam-pane-divider-v"}
				role="separator"
				aria-orientation={isHoriz ? "vertical" : "horizontal"}
				aria-valuenow={Math.round(p.split.ratioBp / 100)}
				aria-valuemin={15}
				aria-valuemax={85}
				data-testid={`pane-divider-${p.split.id}`}
				onPointerDown={startResize}
			/>
			<div className="roam-pane-branch" style={{ flexBasis: secondPct }}>
				<PaneNodeBranch node={p.split.second} leafCount={p.leafCount} props={p.props} />
			</div>
		</div>
	);
}

function PaneNodeBranch({
	node,
	leafCount,
	props,
}: {
	readonly node: PaneNode;
	readonly leafCount: number;
	readonly props: PaneLayoutViewProps;
}): ReactNode {
	if (node.type === "leaf") {
		return (
			<PaneLeafCard
				leaf={node}
				focused={props.layout.focusedPaneId === node.id}
				zoomed={props.layout.zoomedPaneId === node.id}
				canClosePane={leafCount > 1}
				props={props}
			/>
		);
	}
	return <PaneSplitNode split={node} leafCount={leafCount} props={props} />;
}

function PhonePaneStack({ props }: { readonly props: PaneLayoutViewProps }): ReactNode {
	const leaves = collectLeaves(props.layout.root);
	const focusedLeaf = findLeaf(props.layout.root, props.layout.focusedPaneId) ?? leaves[0] ?? null;
	const activeChip = focusedLeaf
		? (focusedLeaf.chips.find((c) => c.id === focusedLeaf.activeChipId) ?? focusedLeaf.chips[0] ?? null)
		: null;

	return (
		<div className="roam-phone-panes" data-testid="phone-pane-stack">
			<div className="roam-phone-pane-bar">
				<Button
					className="roam-btn"
					data-testid="phone-back-btn"
					disabled={props.layout.phoneStack.length < 2}
					onClick={props.onPhoneBack}
				>
					Back
				</Button>
				<div className="roam-phone-chip-strip" role="tablist" aria-label="Open panes">
					{leaves.map((leaf) => {
						const chip = leaf.chips.find((c) => c.id === leaf.activeChipId) ?? leaf.chips[0];
						const isFocused = leaf.id === focusedLeaf?.id;
						return (
							<button
								key={leaf.id}
								type="button"
								className={isFocused ? "roam-phone-chip roam-phone-chip-active" : "roam-phone-chip"}
								data-testid={`phone-pane-chip-${leaf.id}`}
								aria-pressed={isFocused}
								onClick={() => props.onFocusPane(leaf.id)}
							>
								{chip ? chip.title : leaf.id}
							</button>
						);
					})}
				</div>
			</div>
			{focusedLeaf ? (
				<section
					className="roam-pane-leaf roam-pane-leaf-focused"
					data-testid={`pane-leaf-${focusedLeaf.id}`}
					data-pane-leaf="true"
					data-pane-id={focusedLeaf.id}
					data-focused="true"
				>
					<div className="roam-pane-body" data-testid={`pane-body-${focusedLeaf.id}`}>
						{activeChip ? props.renderChipContent(focusedLeaf, activeChip) : <p className="roam-muted">Empty pane</p>}
					</div>
				</section>
			) : null}
		</div>
	);
}

const KEY_COMMANDS = new Set(["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "\\", "-", "w", "z", "[", "]"]);

export function PaneLayoutView(props: PaneLayoutViewProps): ReactNode {
	const leaves = collectLeaves(props.layout.root);
	const zoomedLeaf = props.layout.zoomedPaneId ? findLeaf(props.layout.root, props.layout.zoomedPaneId) : null;

	const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>): void => {
		if (!e.altKey || !KEY_COMMANDS.has(e.key)) return;
		e.preventDefault();
		props.onKeyCommand(e.key, e.shiftKey);
	};

	if (props.isPhone) {
		return <PhonePaneStack props={props} />;
	}

	return (
		<div className="roam-pane-layout" data-testid="desktop-pane-layout" onKeyDown={handleKeyDown}>
			{zoomedLeaf ? (
				<PaneLeafCard
					leaf={zoomedLeaf}
					focused
					zoomed
					canClosePane={leaves.length > 1}
					props={props}
				/>
			) : (
				<PaneNodeBranch node={props.layout.root} leafCount={leaves.length} props={props} />
			)}
		</div>
	);
}
