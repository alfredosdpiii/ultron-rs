import {
	BRIDGE_CHANNEL,
	ERROR_MAX,
	ID_MAX,
	PRESENCE_MAX,
	RUN_VALUE_MAX,
	STATE_OPS_MAX,
	downloadName,
	type StateDeltaOp,
	type WidgetFrameMessage,
} from "./types.ts";

function isId(value: unknown): value is string {
	return typeof value === "string" && value !== "" && value.length <= ID_MAX;
}

export function redactWidgetUrl(text: string, secretHref?: string): string {
	let out = text;
	if (secretHref && secretHref.length > 0) {
		out = out.split(secretHref).join("widget");
	}
	out = out.replace(/https?:\/\/[^\s"'<>)]*\/widgets\/frame\/[^\s"'<>)]*/g, "widget");
	out = out.replace(/\/(?:_ultron-roam|_p4)\/widgets\/frame\/[^\s"'<>)]*/g, "widget");
	return out.slice(0, ERROR_MAX);
}

function isValidKey(value: unknown): value is string {
	return typeof value === "string" && value.length > 0 && value.length <= 256;
}

type OpParser = (rec: Record<string, unknown>) => StateDeltaOp | undefined;

const STATE_OP_PARSERS: Readonly<Record<string, OpParser>> = {
	set: (rec) => (isValidKey(rec.key) ? { op: "set", key: rec.key, value: rec.value } : undefined),
	delete: (rec) => (isValidKey(rec.key) ? { op: "delete", key: rec.key } : undefined),
	merge: (rec) =>
		typeof rec.values === "object" && rec.values !== null && !Array.isArray(rec.values)
			? { op: "merge", values: rec.values as Record<string, unknown> }
			: undefined,
	increment: (rec) =>
		isValidKey(rec.key) && typeof rec.delta === "number" && Number.isFinite(rec.delta)
			? { op: "increment", key: rec.key, delta: rec.delta }
			: undefined,
};

function parseStateOp(raw: unknown): StateDeltaOp | undefined {
	if (typeof raw !== "object" || raw === null) return undefined;
	const rec = raw as Record<string, unknown>;
	if (typeof rec.op !== "string") return undefined;
	const parser = Object.hasOwn(STATE_OP_PARSERS, rec.op) ? STATE_OP_PARSERS[rec.op] : undefined;
	return parser ? parser(rec) : undefined;
}

function parseFrameAnswer(message: Record<string, unknown>): WidgetFrameMessage | undefined {
	if (!isId(message.id) || typeof message.ok !== "boolean") return undefined;
	const id = message.id;
	if (!message.ok) {
		const error = typeof message.error === "string" ? redactWidgetUrl(message.error) : "";
		return { kind: "answer", answer: { id, ok: false, error } };
	}
	if (message.json === undefined) return { kind: "answer", answer: { id, ok: true } };
	if (typeof message.json !== "string") return undefined;
	if (message.json.length > RUN_VALUE_MAX) {
		return {
			kind: "answer",
			answer: {
				id,
				ok: false,
				error: `The value is ${message.json.length} characters of JSON; at most ${RUN_VALUE_MAX}`,
			},
		};
	}
	return { kind: "answer", answer: { id, ok: true, json: message.json } };
}

function parseChangeMessage(message: Record<string, unknown>): WidgetFrameMessage | undefined {
	if (!isId(message.id) || !Array.isArray(message.ops)) return undefined;
	if (message.ops.length === 0 || message.ops.length > STATE_OPS_MAX) return undefined;
	const ops: StateDeltaOp[] = [];
	for (const rawOp of message.ops) {
		const parsed = parseStateOp(rawOp);
		if (!parsed) return undefined;
		ops.push(parsed);
	}
	return { kind: "change", id: message.id, ops };
}

type KindParser = (message: Record<string, unknown>) => WidgetFrameMessage | undefined;

const FRAME_MESSAGE_PARSERS: Readonly<Record<string, KindParser>> = {
	ready: () => ({ kind: "ready" }),
	error: (message) => {
		if (typeof message.text !== "string" || message.text === "") return undefined;
		const kind = message.source === "console" || message.source === "blocked" ? message.source : "uncaught";
		return { kind: "error", report: { kind, text: redactWidgetUrl(message.text) } };
	},
	answer: parseFrameAnswer,
	send: (message) => {
		if (!isId(message.id) || typeof message.json !== "string" || message.json === "") return undefined;
		return { kind: "send", id: message.id, json: message.json };
	},
	change: parseChangeMessage,
	"presence-set": (message) => {
		if (typeof message.json !== "string" || message.json === "" || message.json.length > PRESENCE_MAX) {
			return undefined;
		}
		return { kind: "presence-set", json: message.json };
	},
	download: (message) => {
		if (!isId(message.id) || !(message.file instanceof Blob) || typeof message.name !== "string") {
			return undefined;
		}
		return { kind: "download", id: message.id, file: message.file, name: downloadName(message.name) };
	},
};

/**
 * Trust-boundary parser for postMessage payloads coming from a sandboxed widget iframe.
 */
export function parseWidgetFrameMessage(data: unknown): WidgetFrameMessage | undefined {
	if (typeof data !== "object" || data === null) return undefined;
	const message = data as Record<string, unknown>;
	if (message.channel !== BRIDGE_CHANNEL || typeof message.kind !== "string") return undefined;
	const parser = Object.hasOwn(FRAME_MESSAGE_PARSERS, message.kind) ? FRAME_MESSAGE_PARSERS[message.kind] : undefined;
	return parser ? parser(message) : undefined;
}

/**
 * Verifies strict parent-window identity before accepting any postMessage from a widget frame.
 */
export function isFromBoundFrame(
	frameWindow: Window | null | undefined,
	eventSource: MessageEventSource | null | undefined,
): boolean {
	return frameWindow != null && eventSource === frameWindow;
}
