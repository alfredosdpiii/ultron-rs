import { WireCodecError } from "./wire.ts";

export const BRIDGE_CHANNEL = "pi.html-widgets" as const;
export const WIDGET_BYTES_MAX = 2 * 1024 * 1024;
export const EDITS_MAX = 100;
export const ERROR_MAX = 2_000;
export const ERRORS_MAX = 20;
export const RUN_CODE_MAX = 256 * 1024;
export const RUN_VALUE_MAX = 1024 * 1024;
export const SEND_MAX = 64 * 1024;
export const STATE_BYTES_MAX = 1024 * 1024;
export const STATE_OPS_MAX = 4_096;
export const PRESENCE_MAX = 4 * 1024;
export const ID_MAX = 64;

const DOWNLOAD_NAME_BYTES_MAX = 200;
const DOWNLOAD_EXTENSION_MAX = 17;
const DOWNLOAD_TEXT_MAX = 4_096;
const UTF8_ENC = new TextEncoder();

export type ErrorKind = "console" | "uncaught" | "blocked";
export type ErrorReport = { readonly kind: ErrorKind; readonly text: string };
export type FrameAnswer =
	| { readonly id: string; readonly ok: true; readonly json?: string }
	| { readonly id: string; readonly ok: false; readonly error: string };

export type BridgeMessage =
	| { readonly kind: "ready" }
	| { readonly kind: "error"; readonly report: ErrorReport }
	| { readonly kind: "answer"; readonly answer: FrameAnswer }
	| { readonly kind: "send"; readonly id: string; readonly json: string }
	| { readonly kind: "change"; readonly id: string; readonly ops: readonly unknown[] }
	| { readonly kind: "presence-set"; readonly json: string }
	| { readonly kind: "download"; readonly id: string; readonly name: string; readonly mime: string; readonly size: number };

export type BridgeCall = BridgeMessage;

function bridgeErr(message: string): WireCodecError {
	return new WireCodecError("invalid", "args", "invalid_bridge_message", message);
}

function parseId(value: unknown): string {
	if (typeof value !== "string" || value.length === 0 || value.length > ID_MAX) {
		throw bridgeErr(`bridge message id length must be in 1..=${ID_MAX}`);
	}
	return value;
}

function parseBoundedJsonText(value: unknown, maxLen: number, label: string): string {
	if (typeof value !== "string" || value === "") {
		throw bridgeErr(`${label} requires non-empty string json`);
	}
	if (value.length > maxLen) {
		throw new WireCodecError("too_large", "part", "invalid_bridge_message", `${label} exceeds limit (${maxLen})`);
	}
	return value;
}

export function withinSend(json: string): boolean {
	return json.length <= SEND_MAX;
}

export function downloadName(text: string): string {
	const name = text
		.slice(0, DOWNLOAD_TEXT_MAX)
		.toWellFormed()
		.replace(/\p{Cf}/gu, "")
		.replace(/[\s\p{Cc}]+/gu, (run) => (/\s/.test(run) ? " " : ""))
		.replace(/[/\\:*?"<>|]/g, "_")
		.replace(/^[. ]+|[. ]+$/g, "");
	if (name === "") return "download";
	const dot = name.lastIndexOf(".");
	const extension = dot > 0 && name.length - dot <= DOWNLOAD_EXTENSION_MAX ? name.slice(dot) : "";
	let room = DOWNLOAD_NAME_BYTES_MAX - UTF8_ENC.encode(extension).byteLength;
	let base = "";
	for (const ch of name.slice(0, name.length - extension.length)) {
		room -= UTF8_ENC.encode(ch).byteLength;
		if (room < 0) break;
		base += ch;
	}
	return `${base.trimEnd()}${extension}`;
}

function parseAnswer(msg: Record<string, unknown>): BridgeMessage {
	const id = parseId(msg.id);
	if (typeof msg.ok !== "boolean") throw bridgeErr("bridge answer requires boolean ok");
	if (!msg.ok) {
		const error = typeof msg.error === "string" ? msg.error.slice(0, ERROR_MAX) : "";
		return { kind: "answer", answer: { id, ok: false, error } };
	}
	if (msg.json === undefined) return { kind: "answer", answer: { id, ok: true } };
	if (typeof msg.json !== "string") throw bridgeErr("bridge answer json must be a string when present");
	if (msg.json.length > RUN_VALUE_MAX) {
		const error = `The value is ${msg.json.length} characters of JSON; at most ${RUN_VALUE_MAX}`;
		return { kind: "answer", answer: { id, ok: false, error } };
	}
	return { kind: "answer", answer: { id, ok: true, json: msg.json } };
}

const BRIDGE_PARSERS: Record<string, (msg: Record<string, unknown>) => BridgeMessage> = {
	ready: () => ({ kind: "ready" }),
	error: (msg) => {
		if (typeof msg.text !== "string" || msg.text === "") {
			throw bridgeErr("bridge error requires non-empty string text");
		}
		const kind: ErrorKind = msg.source === "console" || msg.source === "blocked" ? msg.source : "uncaught";
		return { kind: "error", report: { kind, text: msg.text.slice(0, ERROR_MAX) } };
	},
	answer: parseAnswer,
	send: (msg) => ({
		kind: "send",
		id: parseId(msg.id),
		json: parseBoundedJsonText(msg.json, SEND_MAX, "bridge send"),
	}),
	change: (msg) => {
		const id = parseId(msg.id);
		if (!Array.isArray(msg.ops) || msg.ops.length === 0 || msg.ops.length > STATE_OPS_MAX) {
			throw bridgeErr(`bridge change ops length must be in 1..=${STATE_OPS_MAX}`);
		}
		return { kind: "change", id, ops: msg.ops };
	},
	"presence-set": (msg) => ({
		kind: "presence-set",
		json: parseBoundedJsonText(msg.json, PRESENCE_MAX, "bridge presence-set"),
	}),
	download: (msg) => {
		const id = parseId(msg.id);
		if (typeof msg.name !== "string") throw bridgeErr("bridge download requires string name");
		if (typeof msg.mime !== "string") throw bridgeErr("bridge download requires string mime");
		if (typeof msg.size !== "number" || !Number.isInteger(msg.size) || msg.size < 0) {
			throw bridgeErr("bridge download requires non-negative integer size");
		}
		return { kind: "download", id, name: downloadName(msg.name), mime: msg.mime, size: msg.size };
	},
};

export function parseBridgeMessage(data: unknown): BridgeMessage {
	if (typeof data !== "object" || data === null || Array.isArray(data)) {
		throw bridgeErr("bridge message must be a JSON object");
	}
	const msg = data as Record<string, unknown>;
	if (msg.channel !== BRIDGE_CHANNEL) throw bridgeErr("missing or mismatched bridge channel");
	const kind = typeof msg.kind === "string" ? msg.kind : "";
	const parser = Object.hasOwn(BRIDGE_PARSERS, kind) ? BRIDGE_PARSERS[kind] : undefined;
	if (parser === undefined) throw bridgeErr(`unknown bridge message kind '${String(msg.kind)}'`);
	return parser(msg);
}
