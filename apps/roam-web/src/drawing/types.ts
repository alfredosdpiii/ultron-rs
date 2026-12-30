export type BoardRole = "editor" | "readonly";

export type DrawingTool = "select" | "pen" | "rect" | "ellipse" | "line" | "arrow" | "text" | "eraser";

export type ElementKind = "pen" | "rect" | "ellipse" | "line" | "arrow" | "text";

export type CursorInputKind = "mouse" | "pen" | "touch" | "agent";

export type ElementGeometry = {
	readonly x: number;
	readonly y: number;
	readonly w: number;
	readonly h: number;
	readonly rotation?: number;
	readonly points?: readonly number[];
	readonly x2?: number;
	readonly y2?: number;
	readonly text?: string;
	readonly fontSize?: number;
};

export type ElementStyle = {
	readonly color: string;
	readonly strokeWidth: number;
	readonly fill: string;
	readonly opacity?: number;
};

export type BoardElement = {
	readonly id: string;
	readonly kind: ElementKind;
	readonly zOrder: number;
	readonly geometry: ElementGeometry;
	readonly style: ElementStyle;
	readonly deleted: boolean;
	readonly updatedAt: number;
	readonly actorId: string;
	readonly opClock: number;
	readonly source: "human" | "agent";
};

export type CursorPresence = {
	readonly peerId: string;
	readonly x: number;
	readonly y: number;
	readonly color: string;
	readonly label: string;
	readonly kind: CursorInputKind;
	readonly updatedAt: number;
	readonly expiresAt: number;
};

export type BoardOpKind =
	| "create"
	| "move"
	| "resize"
	| "style"
	| "reorder"
	| "delete"
	| "restore"
	| "text"
	| "agent_edit";

export type BoardOpPayload = {
	readonly kind?: ElementKind;
	readonly zOrder?: number;
	readonly geometry?: ElementGeometry;
	readonly style?: Partial<ElementStyle>;
	readonly dx?: number;
	readonly dy?: number;
	readonly text?: string;
	readonly fontSize?: number;
	readonly prevGeometry?: ElementGeometry;
	readonly prevStyle?: ElementStyle;
	readonly prevZOrder?: number;
	readonly prevDeleted?: boolean;
};

export type BoardOp = {
	readonly opId: string;
	readonly boardId: string;
	readonly elementId: string;
	readonly kind: BoardOpKind;
	readonly actorId: string;
	readonly opClock: number;
	readonly updatedAt: number;
	readonly baseClock?: number;
	readonly payload: BoardOpPayload;
	readonly undoOf?: string;
	readonly redoOf?: string;
};

export type BoardSnapshot = {
	readonly schemaVersion: 1;
	readonly boardId: string;
	readonly kind: "pi.canvas.board";
	readonly clock: number;
	readonly opCount: number;
	readonly elements: readonly BoardElement[];
	readonly exportedAt: number;
};

export type NormalizedElement = {
	readonly id: string;
	readonly kind: ElementKind;
	readonly zOrder: number;
	readonly geometry: ElementGeometry;
	readonly style: ElementStyle;
	readonly source: "human" | "agent";
};

export type CameraState = {
	readonly x: number;
	readonly y: number;
	readonly zoom: number;
};

export type BoardState = {
	readonly boardId: string;
	readonly role: BoardRole;
	readonly clock: number;
	readonly ops: readonly BoardOp[];
	readonly opIds: ReadonlySet<string>;
	readonly elementsById: ReadonlyMap<string, BoardElement>;
	readonly orderedElements: readonly BoardElement[];
};

export type MutationResult =
	| { readonly ok: true; readonly state: BoardState; readonly op: BoardOp }
	| { readonly ok: false; readonly reason: "readonly" | "nothing_to_undo" | "nothing_to_redo" | "invalid_op"; readonly state: BoardState };
