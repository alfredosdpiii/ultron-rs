import type { ScrollbackChunk } from "./ansi.ts";

export type TerminalStateKind =
	| { readonly kind: "running" }
	| { readonly kind: "exited"; readonly code: number }
	| { readonly kind: "closed" };

export type TerminalHandleDto = {
	readonly id: string;
	readonly machineId: string;
	readonly pid: number | null;
	readonly seq: number;
	readonly cols: number;
	readonly rows: number;
	readonly ownerPrincipal: string;
	readonly writeGrants: readonly string[];
	readonly state: TerminalStateKind;
	readonly command: string;
	readonly cwd: string;
	readonly createdAtMs: number;
	readonly updatedAtMs: number;
};

export type AttachTicketDto = {
	readonly ticketId: string;
	readonly terminalId: string;
	readonly principal: string;
	readonly writable: boolean;
	readonly issuedAtMs: number;
	readonly expiresAtMs: number;
	readonly used: boolean;
	readonly revoked: boolean;
};

export type TerminalServerEvent =
	| {
			readonly type: "hello";
			readonly terminal: TerminalHandleDto;
			readonly viewer_id: string;
			readonly writable: boolean;
			readonly gap: boolean;
			readonly truncated_before_seq: number;
			readonly chunks: readonly ScrollbackChunk[];
	  }
	| {
			readonly type: "output";
			readonly terminal_id: string;
			readonly seq: number;
			readonly data: string;
			readonly ts_ms: number;
			readonly throttled: boolean;
	  }
	| {
			readonly type: "resize";
			readonly terminal_id: string;
			readonly cols: number;
			readonly rows: number;
	  }
	| {
			readonly type: "state";
			readonly terminal_id: string;
			readonly state: TerminalStateKind;
	  }
	| {
			readonly type: "pong";
			readonly client_ts_ms: number;
			readonly server_ts_ms: number;
	  }
	| {
			readonly type: "error";
			readonly code: string;
			readonly message: string;
	  }
	| {
			readonly type: "revoked";
			readonly terminal_id: string;
			readonly reason: string;
	  };

export type MobileKeyName = "esc" | "tab" | "ctrl-c" | "ctrl-d" | "ctrl-z" | "up" | "down" | "left" | "right" | "enter";

const MOBILE_KEY_MAP: Readonly<Record<MobileKeyName, string>> = {
	esc: "\x1b",
	tab: "\t",
	"ctrl-c": "\x03",
	"ctrl-d": "\x04",
	"ctrl-z": "\x1a",
	up: "\x1b[A",
	down: "\x1b[B",
	left: "\x1b[D",
	right: "\x1b[C",
	enter: "\r",
};

export function encodeMobileKey(key: MobileKeyName): string {
	return MOBILE_KEY_MAP[key];
}

/**
 * Strips escape and control characters from clipboard paste so untrusted clipboard text
 * cannot inject terminal escape sequences or bracketed-paste breakouts.
 */
export function sanitizeClipboardPaste(text: string): string {
	let out = "";
	for (let i = 0; i < text.length; i++) {
		const code = text.charCodeAt(i);
		if (code === 0x1b || (code < 0x20 && code !== 0x0a && code !== 0x09) || code === 0x7f) {
			continue;
		}
		out += text[i];
	}
	return out;
}

export function buildTerminalWsUrl(
	baseHttpUrl: string,
	terminalId: string,
	ticketId: string,
	afterSeq: number,
	cols: number,
	rows: number,
): string {
	const wsBase = baseHttpUrl.replace(/^http:/i, "ws:").replace(/^https:/i, "wss:").replace(/\/$/, "");
	const params = new URLSearchParams({
		id: terminalId,
		ticket: ticketId,
		afterSeq: String(Math.max(0, Math.trunc(afterSeq))),
		cols: String(cols),
		rows: String(rows),
	});
	return `${wsBase}/_ultron-roam/terminals/ws?${params.toString()}`;
}

declare global {
	interface Window {
		__ROAM_BEARER_TOKEN__?: string;
	}
}

export function readBearerToken(): string {
	if (typeof window === "undefined") return "";
	return (
		window.__ROAM_BEARER_TOKEN__ ||
		window.sessionStorage.getItem("roam.bearer.token") ||
		window.localStorage.getItem("ultron.roam.token") ||
		""
	);
}

async function apiJson<T>(url: string, init: RequestInit): Promise<T> {
	const token = readBearerToken();
	const headers: Record<string, string> = {
		"Content-Type": "application/json",
		...(init.headers as Record<string, string> | undefined),
	};
	if (token) {
		headers.Authorization = `Bearer ${token}`;
	}
	const res = await fetch(url, { ...init, headers });
	const body = (await res.json()) as T & { error?: string; message?: string };
	if (!res.ok) {
		throw new Error(body.message || body.error || `HTTP ${res.status}`);
	}
	return body;
}

export async function listTerminals(baseUrl = ""): Promise<readonly TerminalHandleDto[]> {
	const data = await apiJson<{ terminals: TerminalHandleDto[] }>(`${baseUrl}/_ultron-roam/terminals`, { method: "GET" });
	return data.terminals;
}

export async function openTerminal(
	req: {
		readonly id?: string;
		readonly machineId?: string;
		readonly program?: string;
		readonly args?: readonly string[];
		readonly cols?: number;
		readonly rows?: number;
	},
	baseUrl = "",
): Promise<TerminalHandleDto> {
	const data = await apiJson<{ terminal: TerminalHandleDto }>(`${baseUrl}/_ultron-roam/terminals`, {
		method: "POST",
		body: JSON.stringify(req),
	});
	return data.terminal;
}

export async function issueAttachTicket(
	terminalId: string,
	writable = true,
	baseUrl = "",
): Promise<AttachTicketDto> {
	const data = await apiJson<{ ticket: AttachTicketDto }>(`${baseUrl}/_ultron-roam/terminals/ticket`, {
		method: "POST",
		body: JSON.stringify({ id: terminalId, writable }),
	});
	return data.ticket;
}

export async function closeTerminal(terminalId: string, baseUrl = ""): Promise<TerminalHandleDto> {
	const data = await apiJson<{ terminal: TerminalHandleDto }>(`${baseUrl}/_ultron-roam/terminals/close`, {
		method: "POST",
		body: JSON.stringify({ id: terminalId }),
	});
	return data.terminal;
}


export type TerminalSocketCallbacks = {
	readonly onOpen: () => void;
	readonly onEvent: (ev: TerminalServerEvent) => void;
	readonly onClose: (code: number) => void;
};

export function openTerminalSocket(
	baseHttpUrl: string,
	terminalId: string,
	ticketId: string,
	afterSeq: number,
	cols: number,
	rows: number,
	callbacks: TerminalSocketCallbacks,
): WebSocket {
	const wsUrl = buildTerminalWsUrl(baseHttpUrl, terminalId, ticketId, afterSeq, cols, rows);
	const token = readBearerToken();
	const protocols = token ? ["roam.terminals.v1", `pi.token.${token}`] : ["roam.terminals.v1"];
	const ws = new WebSocket(wsUrl, protocols);
	ws.onopen = () => callbacks.onOpen();
	ws.onmessage = (ev) => {
		if (typeof ev.data === "string") {
			callbacks.onEvent(JSON.parse(ev.data) as TerminalServerEvent);
		}
	};
	ws.onclose = (ev) => callbacks.onClose(ev.code);
	return ws;
}
