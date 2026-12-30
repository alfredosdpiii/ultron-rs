import { type ReactNode, memo } from "react";
import type { BoardElement, CursorPresence } from "./types.ts";

function buildPenPath(points: readonly number[] | undefined): string {
	if (!points || points.length < 2) return "";
	let d = `M ${points[0]} ${points[1]}`;
	for (let i = 2; i + 1 < points.length; i += 2) {
		d += ` L ${points[i]} ${points[i + 1]}`;
	}
	return d;
}

function renderShape(el: BoardElement, selected: boolean, onSelect: (id: string, shift: boolean) => void): ReactNode {
	const { x, y, w, h, x2, y2, points, text, fontSize } = el.geometry;
	const stroke = selected ? "#2563eb" : el.style.color;
	const sw = selected ? el.style.strokeWidth + 1.5 : el.style.strokeWidth;
	const common = {
		"data-testid": `canvas-el-${el.id}`,
		"data-element-id": el.id,
		"data-element-kind": el.kind,
		"data-element-source": el.source,
		"data-z-order": el.zOrder,
		onClick: (e: React.MouseEvent) => {
			e.stopPropagation();
			onSelect(el.id, e.shiftKey);
		},
		style: { cursor: "pointer" },
	};

	switch (el.kind) {
		case "rect":
			return <rect key={el.id} {...common} x={x} y={y} width={w} height={h} stroke={stroke} strokeWidth={sw} fill={el.style.fill} />;
		case "ellipse":
			return (
				<ellipse
					key={el.id}
					{...common}
					cx={x + w / 2}
					cy={y + h / 2}
					rx={Math.abs(w) / 2}
					ry={Math.abs(h) / 2}
					stroke={stroke}
					strokeWidth={sw}
					fill={el.style.fill}
				/>
			);
		case "line":
		case "arrow":
			return (
				<line
					key={el.id}
					{...common}
					x1={x}
					y1={y}
					x2={x2 ?? x + w}
					y2={y2 ?? y + h}
					stroke={stroke}
					strokeWidth={sw}
					markerEnd={el.kind === "arrow" ? "url(#canvas-arrowhead)" : undefined}
				/>
			);
		case "pen":
			return (
				<path
					key={el.id}
					{...common}
					d={buildPenPath(points)}
					stroke={stroke}
					strokeWidth={sw}
					fill="none"
					strokeLinecap="round"
					strokeLinejoin="round"
				/>
			);
		case "text":
			return (
				<text key={el.id} {...common} x={x} y={y + (fontSize ?? 18)} fill={stroke} fontSize={fontSize ?? 18}>
					{text ?? ""}
				</text>
			);
	}
}

export const BoardElementsLayer = memo(function BoardElementsLayer(props: {
	readonly elements: readonly BoardElement[];
	readonly selectedIds: ReadonlySet<string>;
	readonly onSelect: (id: string, shift: boolean) => void;
}): ReactNode {
	return (
		<g data-testid="canvas-elements-layer">
			{props.elements.map((el) => renderShape(el, props.selectedIds.has(el.id), props.onSelect))}
		</g>
	);
});

export const BoardCursorOverlay = memo(function BoardCursorOverlay(props: {
	readonly cursors: readonly CursorPresence[];
}): ReactNode {
	return (
		<g data-testid="canvas-cursor-overlay" style={{ pointerEvents: "none" }}>
			{props.cursors.map((c) => (
				<g
					key={c.peerId}
					data-testid={`canvas-cursor-${c.peerId}`}
					data-peer-id={c.peerId}
					data-cursor-kind={c.kind}
					data-x={c.x}
					data-y={c.y}
					transform={`translate(${c.x}, ${c.y})`}
				>
					<circle r={5} fill={c.color} stroke="#ffffff" strokeWidth={1.5} />
					<rect x={8} y={-10} width={Math.max(48, c.label.length * 7 + 12)} height={18} rx={4} fill={c.color} />
					<text x={14} y={3} fill="#ffffff" fontSize={11} fontFamily="sans-serif">
						{c.label}
					</text>
				</g>
			))}
		</g>
	);
});
