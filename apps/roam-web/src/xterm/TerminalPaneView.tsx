import { Button } from "@base-ui/react/button";
import { type ClipboardEvent, type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import {
	type TerminalBufferState,
	applyTerminalChunk,
	applyTerminalReplay,
	createTerminalBuffer,
	parseAnsiLine,
} from "./ansi.ts";
import {
	type MobileKeyName,
	type TerminalHandleDto,
	type TerminalServerEvent,
	closeTerminal,
	encodeMobileKey,
	issueAttachTicket,
	openTerminal,
	openTerminalSocket,
	sanitizeClipboardPaste,
} from "./client.ts";

export type TerminalPaneViewProps = {
	readonly terminalId?: string;
	readonly machineId?: string;
	readonly cols?: number;
	readonly rows?: number;
	readonly baseUrl?: string;
	readonly onClosed?: (terminalId: string) => void;
};

type ConnectionPhase = "idle" | "connecting" | "connected" | "disconnected" | "revoked" | "closed";

type SessionState = {
	readonly activeId: string;
	readonly handle: TerminalHandleDto | null;
	readonly buffer: TerminalBufferState;
	readonly phase: ConnectionPhase;
	readonly writable: boolean;
	readonly errorMsg: string | null;
};

const MOBILE_KEYS: readonly { readonly key: MobileKeyName; readonly label: string }[] = [
	{ key: "esc", label: "Esc" },
	{ key: "tab", label: "Tab" },
	{ key: "ctrl-c", label: "Ctrl+C" },
	{ key: "ctrl-d", label: "Ctrl+D" },
	{ key: "up", label: "↑" },
	{ key: "down", label: "↓" },
	{ key: "left", label: "←" },
	{ key: "right", label: "→" },
];

function reduceServerEvent(prev: SessionState, ev: TerminalServerEvent): SessionState {
	switch (ev.type) {
		case "hello":
			return {
				...prev,
				activeId: ev.terminal.id,
				handle: ev.terminal,
				writable: ev.writable,
				buffer: applyTerminalReplay(prev.buffer, ev.chunks, ev.gap, ev.truncated_before_seq),
			};
		case "output":
			return {
				...prev,
				buffer: applyTerminalChunk(prev.buffer, { seq: ev.seq, data: ev.data, tsMs: ev.ts_ms }),
			};
		case "resize":
			return {
				...prev,
				handle: prev.handle ? { ...prev.handle, cols: ev.cols, rows: ev.rows } : prev.handle,
			};
		case "state":
			return {
				...prev,
				handle: prev.handle ? { ...prev.handle, state: ev.state } : prev.handle,
				phase: ev.state.kind === "closed" ? "closed" : prev.phase,
			};
		case "revoked":
			return { ...prev, phase: "revoked", writable: false, errorMsg: `Viewer revoked: ${ev.reason}` };
		case "error":
			return { ...prev, errorMsg: ev.message };
		case "pong":
			return prev;
	}
}

export function TerminalPaneView(props: TerminalPaneViewProps): ReactNode {
	const [reconnectNonce, setReconnectNonce] = useState<number>(0);
	const [buffer, setBuffer] = useState<TerminalBufferState>(() => createTerminalBuffer(2000));
	const [activeId, setActiveId] = useState<string>(props.terminalId ?? "");

	const effectiveId = props.terminalId || activeId;

	return (
		<TerminalSessionPane
			key={`${effectiveId}:${reconnectNonce}`}
			{...props}
			terminalId={effectiveId}
			initialBuffer={buffer}
			onSyncBuffer={setBuffer}
			onResolvedId={setActiveId}
			onRequestReconnect={() => setReconnectNonce((n) => n + 1)}
		/>
	);
}

type TerminalSessionPaneProps = TerminalPaneViewProps & {
	readonly initialBuffer: TerminalBufferState;
	readonly onSyncBuffer: (buf: TerminalBufferState) => void;
	readonly onResolvedId: (id: string) => void;
	readonly onRequestReconnect: () => void;
};

function TerminalSessionPane({
	terminalId = "",
	machineId = "local",
	cols = 80,
	rows = 24,
	baseUrl = "",
	onClosed,
	initialBuffer,
	onSyncBuffer,
	onResolvedId,
	onRequestReconnect,
}: TerminalSessionPaneProps): ReactNode {
	const [session, setSession] = useState<SessionState>(() => ({
		activeId: terminalId,
		handle: null,
		buffer: initialBuffer,
		phase: "connecting",
		writable: true,
		errorMsg: null,
	}));
	const [inputDraft, setInputDraft] = useState<string>("");
	const wsRef = useRef<WebSocket | null>(null);

	useMountEffect(() => {
		let cancelled = false;
		const resolvedBase = baseUrl || (typeof window !== "undefined" ? window.location.origin : "");

		async function start() {
			let id = terminalId;
			if (!id) {
				const created = await openTerminal({ machineId, cols, rows }, baseUrl);
				if (cancelled) return;
				id = created.id;
				onResolvedId(id);
				setSession((prev) => ({ ...prev, activeId: id, handle: created }));
			}
			const ticket = await issueAttachTicket(id, true, baseUrl);
			if (cancelled) return;
			const sock = openTerminalSocket(resolvedBase, id, ticket.ticketId, initialBuffer.lastSeq, cols, rows, {
				onOpen: () => {
					if (!cancelled) setSession((prev) => ({ ...prev, phase: "connected", writable: ticket.writable }));
				},
				onEvent: (ev) => {
					if (cancelled) return;
					setSession((prev) => {
						const next = reduceServerEvent(prev, ev);
						if (next.buffer !== prev.buffer) onSyncBuffer(next.buffer);
						return next;
					});
				},
				onClose: (code) => {
					if (cancelled) return;
					setSession((prev) => {
						if (code === 4003) return { ...prev, phase: "revoked", writable: false };
						if (prev.phase === "closed" || prev.phase === "revoked") return prev;
						return { ...prev, phase: "disconnected" };
					});
				},
			});
			wsRef.current = sock;
		}

		void start().catch((err: unknown) => {
			if (!cancelled) {
				const msg = err instanceof Error ? err.message : String(err);
				setSession((prev) => ({ ...prev, phase: "disconnected", errorMsg: msg }));
			}
		});

		return () => {
			cancelled = true;
			const sock = wsRef.current;
			wsRef.current = null;
			if (sock && (sock.readyState === WebSocket.OPEN || sock.readyState === WebSocket.CONNECTING)) {
				sock.close(1000, "pane_unmount");
			}
		};
	});

	const sendInput = (data: string) => {
		const sock = wsRef.current;
		if (!session.writable || !sock || sock.readyState !== WebSocket.OPEN || data.length === 0) return;
		sock.send(JSON.stringify({ type: "input", data }));
	};

	const handlePaste = (ev: ClipboardEvent<HTMLInputElement>) => {
		ev.preventDefault();
		const cleaned = sanitizeClipboardPaste(ev.clipboardData.getData("text/plain"));
		if (cleaned.length > 0) sendInput(cleaned);
	};

	const handleKeyDown = (ev: KeyboardEvent<HTMLInputElement>) => {
		if (ev.key === "Enter") {
			ev.preventDefault();
			sendInput(`${inputDraft}\r`);
			setInputDraft("");
		} else if (ev.ctrlKey && ev.key.toLowerCase() === "c") {
			ev.preventDefault();
			sendInput(encodeMobileKey("ctrl-c"));
		}
	};

	const handleExplicitClose = async () => {
		if (!session.activeId) return;
		try {
			const closed = await closeTerminal(session.activeId, baseUrl);
			setSession((prev) => ({ ...prev, handle: closed, phase: "closed" }));
			onClosed?.(session.activeId);
		} catch (err: unknown) {
			const msg = err instanceof Error ? err.message : String(err);
			setSession((prev) => ({ ...prev, errorMsg: msg }));
		}
	};

	const stateText =
		session.phase === "revoked"
			? "revoked"
			: session.handle?.state.kind === "exited"
				? `exited(${session.handle.state.code})`
				: session.handle?.state.kind === "closed"
					? "closed"
					: session.phase;

	return (
		<section
			className="roam-terminal-pane"
			data-testid="terminal-pane"
			data-terminal-id={session.activeId}
			data-terminal-pid={session.handle?.pid ?? ""}
			data-terminal-seq={String(session.buffer.lastSeq)}
			data-terminal-phase={session.phase}
		>
			<div className="roam-terminal-warning" data-testid="terminal-persistence-warning" role="note">
				Persistent terminal: running processes survive closing this pane, plugin apply, and server restart until you
				click Close PTY.
			</div>

			<header className="roam-terminal-header" data-testid="terminal-meta">
				<span data-testid="terminal-id-badge">{session.activeId || "new-terminal"}</span>
				<span data-testid="terminal-pid-badge">pid:{session.handle?.pid ?? "-"}</span>
				<span data-testid="terminal-seq">seq:{session.buffer.lastSeq}</span>
				<span data-testid="terminal-status">{stateText}</span>
				{!session.writable ? (
					<span className="roam-terminal-readonly" data-testid="terminal-readonly-badge">
						Read-only
					</span>
				) : null}
				<Button
					type="button"
					className="roam-btn"
					data-testid="terminal-reconnect-btn"
					onClick={onRequestReconnect}
				>
					Reconnect
				</Button>
				<Button
					type="button"
					className="roam-btn roam-btn-danger"
					data-testid="terminal-close-btn"
					onClick={() => void handleExplicitClose()}
				>
					Close PTY
				</Button>
			</header>

			{session.buffer.gapCount > 0 ? (
				<div className="roam-terminal-gap" data-testid="terminal-gap-banner">
					Scrollback truncated before seq {session.buffer.truncatedBeforeSeq} ({session.buffer.gapCount} gap)
				</div>
			) : null}
			{session.errorMsg ? (
				<div className="roam-terminal-error" data-testid="terminal-error" role="alert">
					{session.errorMsg}
				</div>
			) : null}

			<pre className="roam-terminal-screen" data-testid="terminal-output" aria-live="off">
				{session.buffer.lines.map((line) => (
					<div key={`line-${line.id}`} className="roam-terminal-line">
						{parseAnsiLine(line.text).map((span) => (
							<span
								key={`${line.id}-${span.id}`}
								style={{
									color: span.style.fg,
									backgroundColor: span.style.bg,
									fontWeight: span.style.bold ? 700 : undefined,
									opacity: span.style.dim ? 0.65 : undefined,
									textDecoration: span.style.underline ? "underline" : undefined,
								}}
							>
								{span.text}
							</span>
						))}
					</div>
				))}
			</pre>

			<div className="roam-terminal-key-row" data-testid="terminal-key-row" role="toolbar" aria-label="Terminal keys">
				{MOBILE_KEYS.map((item) => (
					<button
						key={item.key}
						type="button"
						className="roam-terminal-key"
						data-testid={`terminal-key-${item.key}`}
						disabled={!session.writable || session.phase !== "connected"}
						onClick={() => sendInput(encodeMobileKey(item.key))}
					>
						{item.label}
					</button>
				))}
			</div>

			<div className="roam-terminal-input-row">
				<input
					type="text"
					className="roam-input"
					data-testid="terminal-input"
					aria-label="Terminal command input"
					disabled={!session.writable || session.phase !== "connected"}
					placeholder={session.writable ? "Type command and press Enter..." : "Read-only terminal"}
					value={inputDraft}
					onChange={(e) => setInputDraft(e.target.value)}
					onKeyDown={handleKeyDown}
					onPaste={handlePaste}
				/>
			</div>
		</section>
	);
}
