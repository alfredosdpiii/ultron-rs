import { Button } from "@base-ui/react/button";
import { type CSSProperties, type ReactNode, useCallback, useMemo, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import { BoardCursorOverlay, BoardElementsLayer } from "./BoardSvgLayer.tsx";
import {
	CanvasBoardController,
	type CanvasTestHandle,
	PALETTE_COLORS,
	makeElementOp,
	pickPeerColor,
	readBoardQueryConfig,
} from "./controller.ts";
import { applyPinchZoom, buildSnapshot, exportJson, exportSvg, panCamera, visibleElements, zoomCameraAt } from "./reconcile.ts";
import { sortCursors } from "./sync.ts";
import type { CameraState, CursorInputKind, DrawingTool } from "./types.ts";

const TOOLS: readonly DrawingTool[] = ["select", "pen", "rect", "ellipse", "line", "arrow", "text", "eraser"];
const INITIAL_CAMERA: CameraState = { x: 0, y: 0, zoom: 1 };
const ROOT_STYLE: CSSProperties = { maxWidth: "100%", overflowX: "hidden", boxSizing: "border-box" };
const TOOLBAR_STYLE: CSSProperties = { display: "flex", flexWrap: "wrap", gap: "0.35rem", alignItems: "center", marginBottom: "0.5rem" };
const BOARD_FRAME_STYLE: CSSProperties = {
	position: "relative",
	width: "100%",
	height: "460px",
	border: "1px solid var(--roam-border, #cbd5e1)",
	borderRadius: "8px",
	overflow: "hidden",
	background: "#ffffff",
	touchAction: "none",
};

declare global {
	interface Window {
		__roamCanvas?: CanvasTestHandle;
	}
}

function getTouchPair(list: React.TouchList): { readonly dist: number; readonly midClientX: number; readonly midClientY: number } | null {
	if (list.length !== 2) return null;
	const first = list.item(0);
	const second = list.item(1);
	if (!first || !second) return null;
	return {
		dist: Math.hypot(second.clientX - first.clientX, second.clientY - first.clientY),
		midClientX: (first.clientX + second.clientX) / 2,
		midClientY: (first.clientY + second.clientY) / 2,
	};
}

function toPointerKind(pointerType: string): CursorInputKind {
	if (pointerType === "pen") return "pen";
	if (pointerType === "touch") return "touch";
	return "mouse";
}

export function CanvasBoardView(): ReactNode {
	const controller = useMemo(() => new CanvasBoardController(readBoardQueryConfig()), []);
	const [, setTick] = useState(0);
	const [tool, setTool] = useState<DrawingTool>("rect");
	const [color, setColor] = useState<string>(() => pickPeerColor(controller.config.peerId));
	const [strokeWidth, setStrokeWidth] = useState<number>(2);
	const [camera, setCamera] = useState<CameraState>(INITIAL_CAMERA);
	const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(() => new Set());
	const [lastExport, setLastExport] = useState<string>("");

	const svgRef = useRef<SVGSVGElement | null>(null);
	const pinchRef = useRef<number | null>(null);
	const panDragRef = useRef<{ x: number; y: number } | null>(null);

	useMountEffect(() => {
		focusRouteHeading();
		const unsub = controller.subscribe(() => setTick((n) => n + 1));
		const stopTransport = controller.start();
		window.__roamCanvas = controller.toTestHandle();
		return () => {
			delete window.__roamCanvas;
			stopTransport();
			unsub();
		};
	});

	const handleSelectElement = useCallback((id: string, shift: boolean) => {
		if (tool === "eraser") {
			controller.deleteElement(id);
			return;
		}
		setSelectedIds((prev) => {
			const next = shift ? new Set(prev) : new Set<string>();
			if (shift && next.has(id)) next.delete(id);
			else next.add(id);
			return next;
		});
	}, [controller, tool]);

	const handleBoardPointerDown = useCallback((e: React.PointerEvent<SVGSVGElement>) => {
		const svg = svgRef.current;
		if (!svg) return;
		if (tool === "select") {
			if (e.target === svg) {
				setSelectedIds(new Set());
				panDragRef.current = { x: e.clientX, y: e.clientY };
			}
			return;
		}
		if (tool === "eraser") return;
		const rect = svg.getBoundingClientRect();
		const x = (e.clientX - rect.left - camera.x) / camera.zoom;
		const y = (e.clientY - rect.top - camera.y) / camera.zoom;
		controller.sendCursor(x, y, color, toPointerKind(e.pointerType));
		controller.commitLocal(
			makeElementOp({
				state: controller.board,
				actorId: controller.config.peerId,
				kind: tool,
				x,
				y,
				color,
				strokeWidth,
				source: "human",
				textLabel: `${controller.config.label} note`,
			}),
		);
	}, [camera, color, controller, strokeWidth, tool]);

	const handleBoardPointerMove = useCallback((e: React.PointerEvent<SVGSVGElement>) => {
		const svg = svgRef.current;
		if (!svg) return;
		if (panDragRef.current) {
			const dx = e.clientX - panDragRef.current.x;
			const dy = e.clientY - panDragRef.current.y;
			panDragRef.current = { x: e.clientX, y: e.clientY };
			setCamera((prev) => panCamera(prev, dx, dy));
		}
		const rect = svg.getBoundingClientRect();
		const wx = (e.clientX - rect.left - camera.x) / camera.zoom;
		const wy = (e.clientY - rect.top - camera.y) / camera.zoom;
		controller.sendCursor(wx, wy, color, toPointerKind(e.pointerType));
	}, [camera, color, controller]);

	const handleWheel = useCallback((e: React.WheelEvent<SVGSVGElement>) => {
		const svg = svgRef.current;
		if (!svg) return;
		const rect = svg.getBoundingClientRect();
		setCamera((prev) => zoomCameraAt(prev, e.deltaY < 0 ? 1.1 : 0.9, e.clientX - rect.left, e.clientY - rect.top));
	}, []);

	const handleTouchStart = useCallback((e: React.TouchEvent<SVGSVGElement>) => {
		const pair = getTouchPair(e.touches);
		if (pair) pinchRef.current = pair.dist;
	}, []);

	const handleTouchMove = useCallback((e: React.TouchEvent<SVGSVGElement>) => {
		const pair = getTouchPair(e.touches);
		const svg = svgRef.current;
		if (!pair || !pinchRef.current || !svg) return;
		const rect = svg.getBoundingClientRect();
		const prevDist = pinchRef.current;
		pinchRef.current = pair.dist;
		setCamera((prev) => applyPinchZoom(prev, prevDist, pair.dist, pair.midClientX - rect.left, pair.midClientY - rect.top));
	}, []);

	const elements = useMemo(() => visibleElements(controller.board), [controller.board]);
	const sortedCursors = useMemo(() => sortCursors(controller.cursors), [controller.cursors]);

	return (
		<section className="roam-card" data-testid="canvas-board-view" data-board-id={controller.board.boardId} data-role={controller.board.role} style={ROOT_STYLE}>
			<div style={TOOLBAR_STYLE}>
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true" style={{ margin: 0, fontSize: "1.15rem" }}>
					Canvas · {controller.board.boardId}
				</h1>
				<span data-testid="canvas-element-count">{elements.length} elements</span>
				<span data-testid="canvas-zoom-readout">{Math.round(camera.zoom * 100)}%</span>
				<span data-testid="canvas-connection-status">{controller.connected ? "online" : "offline"}</span>
			</div>

			{controller.board.role === "readonly" ? (
				<div role="status" data-testid="canvas-readonly-banner" style={{ padding: "0.4rem 0.6rem", marginBottom: "0.5rem", background: "#fef3c7", borderRadius: "6px" }}>
					Read-only board view: remote updates stay live, local edits are disabled.
				</div>
			) : null}

			<div style={TOOLBAR_STYLE} data-testid="canvas-toolbar">
				{TOOLS.map((item) => (
					<Button key={item} className="roam-btn" data-testid={`canvas-tool-${item}`} data-active={tool === item ? "true" : "false"} onClick={() => setTool(item)}>
						{item}
					</Button>
				))}
				<Button className="roam-btn" data-testid="canvas-undo-btn" disabled={!controller.canUndo()} onClick={() => controller.undo()}>
					Undo
				</Button>
				<Button className="roam-btn" data-testid="canvas-redo-btn" disabled={!controller.canRedo()} onClick={() => controller.redo()}>
					Redo
				</Button>
				<Button className="roam-btn" data-testid="canvas-agent-edit-btn" onClick={() => controller.addAgentElement()}>
					Agent Edit
				</Button>
				<Button className="roam-btn" data-testid="canvas-zoom-in-btn" onClick={() => setCamera((c) => zoomCameraAt(c, 1.25, 200, 150))}>
					+
				</Button>
				<Button className="roam-btn" data-testid="canvas-zoom-out-btn" onClick={() => setCamera((c) => zoomCameraAt(c, 0.8, 200, 150))}>
					-
				</Button>
				<Button className="roam-btn" data-testid="canvas-zoom-reset-btn" onClick={() => setCamera(INITIAL_CAMERA)}>
					Reset
				</Button>
				<Button
					className="roam-btn"
					data-testid="canvas-role-toggle"
					onClick={() => controller.setRole(controller.board.role === "editor" ? "readonly" : "editor")}
				>
					{controller.board.role === "editor" ? "Demote Read-Only" : "Enable Editor"}
				</Button>
				<Button
					className="roam-btn"
					data-testid="canvas-connection-toggle"
					onClick={() => (controller.connected ? controller.disconnect() : controller.reconnect())}
				>
					{controller.connected ? "Disconnect" : "Reconnect"}
				</Button>
				<Button className="roam-btn" data-testid="canvas-snapshot-btn" onClick={() => setLastExport(exportJson(buildSnapshot(controller.board, Date.now())))}>
					Snapshot JSON
				</Button>
				<Button className="roam-btn" data-testid="canvas-export-svg-btn" onClick={() => setLastExport(exportSvg(buildSnapshot(controller.board, Date.now())))}>
					Export SVG
				</Button>
			</div>

			<div style={TOOLBAR_STYLE}>
				{PALETTE_COLORS.map((swatch) => (
					<button
						key={swatch}
						type="button"
						aria-label={`Color ${swatch}`}
						data-testid={`canvas-color-${swatch.slice(1)}`}
						onClick={() => setColor(swatch)}
						style={{
							width: "20px",
							height: "20px",
							borderRadius: "50%",
							background: swatch,
							border: color === swatch ? "2px solid #0f172a" : "1px solid #cbd5e1",
							cursor: "pointer",
						}}
					/>
				))}
				<label style={{ fontSize: "0.85rem" }}>
					Stroke
					<input type="range" min={1} max={8} value={strokeWidth} onChange={(e) => setStrokeWidth(Number(e.target.value))} data-testid="canvas-stroke-width" />
				</label>
				{controller.notice ? <span data-testid="canvas-notice" style={{ fontSize: "0.85rem", color: "#b45309" }}>{controller.notice}</span> : null}
			</div>

			<div style={BOARD_FRAME_STYLE}>
				<svg
					ref={svgRef}
					width="100%"
					height="100%"
					data-testid="canvas-board-svg"
					onPointerDown={handleBoardPointerDown}
					onPointerMove={handleBoardPointerMove}
					onPointerUp={() => {
						panDragRef.current = null;
					}}
					onWheel={handleWheel}
					onTouchStart={handleTouchStart}
					onTouchMove={handleTouchMove}
					onTouchEnd={() => {
						pinchRef.current = null;
					}}
				>
					<defs>
						<marker id="canvas-arrowhead" markerWidth="10" markerHeight="7" refX="10" refY="3.5" orient="auto">
							<polygon points="0 0, 10 3.5, 0 7" fill="#1f2937" />
						</marker>
					</defs>
					<g transform={`translate(${camera.x}, ${camera.y}) scale(${camera.zoom})`}>
						<BoardElementsLayer elements={elements} selectedIds={selectedIds} onSelect={handleSelectElement} />
						<BoardCursorOverlay cursors={sortedCursors} />
					</g>
				</svg>
			</div>

			{lastExport ? (
				<pre data-testid="canvas-export-preview" style={{ maxHeight: "140px", overflow: "auto", fontSize: "0.75rem", marginTop: "0.5rem" }}>
					{lastExport}
				</pre>
			) : null}
		</section>
	);
}
