import { type ReactNode, type UIEvent, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { TranscriptComposer } from "../composer/TranscriptComposer.tsx";
import { buildEntryLink, computeScrollOffsetForEntry, parseEntryLink, resolveEntryIndex } from "../entry-links/index.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	type HistoryEntry,
	type SessionRecord,
	type SessionWsEvent,
	cancelSessionTurn,
	getSessionHistory,
	listSessions,
	openSessionWebSocket,
	submitSessionPrompt,
} from "../sessions/api.ts";
import { type MarkdownBlock, parseMarkdownBlocks } from "./markdown.ts";
import {
	type ActiveStreamTurn,
	type ParticipantRole,
	type RawSessionDebugData,
	type StreamPartPayload,
	type TranscriptState,
	applyHistoryAppended,
	applyHistoryPage,
	applyStreamPart,
	buildSessionInfo,
	computeVirtualWindow,
	createTranscriptState,
	setScrollPosition,
} from "./model.ts";

const ROW_HEIGHT_PX = 88;
const VIEWPORT_HEIGHT_PX = 360;

declare global {
	interface Window {
		__ROAM_TRANSCRIPT_BENCH__?: {
			readonly loadEntries: (entries: readonly HistoryEntry[]) => void;
			readonly pushStreamPart: (part: StreamPartPayload) => void;
			readonly scrollToOffset: (offsetPx: number) => number;
			readonly getState: () => {
				readonly entryCount: number;
				readonly activeText: string;
				readonly pinnedToBottom: boolean;
				readonly scrollTop: number;
				readonly lastPartSeq: number;
			};
		};
	}
}

function readRoleFromQuery(): ParticipantRole {
	const raw = new URLSearchParams(window.location.search).get("role")?.trim().toLowerCase();
	if (raw === "owner" || raw === "admin" || raw === "editor" || raw === "viewer" || raw === "none") return raw;
	return "owner";
}

function readQueryParam(name: string): string {
	return new URLSearchParams(window.location.search).get(name)?.trim() ?? "";
}

function MarkdownBlocksView(props: { readonly source: string; readonly testId?: string }): ReactNode {
	const blocks: readonly MarkdownBlock[] = parseMarkdownBlocks(props.source);
	return (
		<div data-testid={props.testId}>
			{blocks.map((block, idx) => {
				const key = `${block.kind}-${idx}`;
				if (block.kind === "code") {
					return (
						<pre key={key} data-testid="markdown-code-block" data-lang={block.language} data-closed={String(block.closed)}>
							<code>{block.code}</code>
						</pre>
					);
				}
				if (block.kind === "heading") {
					return <h3 key={key}>{block.text}</h3>;
				}
				if (block.kind === "list") {
					return (
						<ul key={key}>
							{block.items.map((item, i) => (
								<li key={`${key}-${i}`}>{item}</li>
							))}
						</ul>
					);
				}
				return <p key={key}>{block.text}</p>;
			})}
		</div>
	);
}

function SessionInfoDrawer(props: {
	readonly session: SessionRecord | null;
	readonly role: ParticipantRole;
	readonly entryCount: number;
	readonly open: boolean;
}): ReactNode {
	if (!props.open) return null;
	const rawDebug: RawSessionDebugData = {
		sessionId: props.session?.id ?? "none",
		model: props.session?.model ?? "roam-default",
		effectivePrompt: `You are Roam assistant for ${props.session?.name ?? "session"}. Bearer sk-live-secret-token-1234567890`,
		contextTokensUsed: props.entryCount * 64,
		contextWindowMax: 200000,
		compactionCount: 0,
		tools: ["read_file", "edit_file", "run_shell", "search_code"],
		branches: [props.session?.activeBranchId ?? "main", "alt-branch"],
		traceEntries: [
			`epoch=${props.session?.activeEpoch ?? 1}`,
			"api_key=sk-proj-sensitive-9988776655",
			`entries=${props.entryCount}`,
		],
	};
	const info = buildSessionInfo(rawDebug, props.role);
	return (
		<aside className="roam-card" data-testid="session-info-panel" data-role={props.role}>
			<h2>Session Info</h2>
			<p data-testid="session-info-model">Model: {info.model}</p>
			<p data-testid="session-info-branches">Branches: {info.branches.join(", ")}</p>
			{info.debugVisible ? (
				<div data-testid="session-info-debug-sections">
					<p data-testid="session-info-prompt">Effective prompt: {info.effectivePrompt}</p>
					<p data-testid="session-info-context">
						Context: {info.contextTokensUsed} / {info.contextWindowMax} (compactions: {info.compactionCount})
					</p>
					<p data-testid="session-info-tools">Tools: {(info.tools ?? []).join(", ")}</p>
					<ul data-testid="session-info-trace">
						{(info.traceEntries ?? []).map((line) => (
							<li key={line}>{line}</li>
						))}
					</ul>
				</div>
			) : (
				<p data-testid="session-info-restricted">Diagnostic details hidden for role: {props.role}</p>
			)}
		</aside>
	);
}

function EntryRow(props: {
	readonly entry: HistoryEntry;
	readonly highlighted: boolean;
	readonly onCopyLink: (entryId: string) => void;
}): ReactNode {
	return (
		<article
			className="roam-transcript-entry"
			data-testid={`transcript-entry-${props.entry.entryId}`}
			data-entry-seq={props.entry.seq}
			data-entry-role={props.entry.role}
			data-highlighted={props.highlighted ? "true" : "false"}
			style={{
				minHeight: `${ROW_HEIGHT_PX}px`,
				borderBottom: "1px solid #333",
				padding: "8px",
				background: props.highlighted ? "rgba(250, 204, 21, 0.18)" : undefined,
			}}
		>
			<header>
				<strong>{props.entry.role}</strong> <span>#{props.entry.seq}</span>{" "}
				<button type="button" onClick={() => props.onCopyLink(props.entry.entryId)}>
					Link
				</button>
			</header>
			<MarkdownBlocksView source={props.entry.content} testId={`entry-body-${props.entry.entryId}`} />
		</article>
	);
}

function ActiveStreamCard(props: { readonly turn: ActiveStreamTurn }): ReactNode {
	return (
		<article
			className="roam-transcript-entry"
			data-testid="active-stream-card"
			data-turn-id={props.turn.turnId}
			data-last-part-seq={props.turn.lastPartSeq}
			style={{ padding: "8px", borderTop: "1px dashed #666" }}
		>
			<strong>streaming</strong>
			<MarkdownBlocksView source={props.turn.text} testId="active-stream-text" />
			{props.turn.tools.map((tool) => (
				<div key={tool.callId} data-testid="tool-card">
					Tool {tool.name}: {tool.status}
				</div>
			))}
			{props.turn.usage ? (
				<div data-testid="usage-card">
					Tokens: {props.turn.usage.inputTokens} in / {props.turn.usage.outputTokens} out (${props.turn.usage.estimatedCostUsd})
				</div>
			) : null}
		</article>
	);
}

export function TranscriptView(): ReactNode {
	const initialSessionId = readQueryParam("session");
	const initialProviderUrl = readQueryParam("providerUrl");
	const [role] = useState<ParticipantRole>(() => readRoleFromQuery());
	const [sessions, setSessions] = useState<readonly SessionRecord[]>([]);
	const [sessionId, setSessionId] = useState<string>(initialSessionId);
	const [state, setState] = useState<TranscriptState>(() => createTranscriptState(initialSessionId || "default"));
	const [wsStatus, setWsStatus] = useState<"idle" | "connecting" | "connected" | "closed">("idle");
	const [infoOpen, setInfoOpen] = useState(false);
	const [statusMsg, setStatusMsg] = useState("");
	const closeWsRef = useRef<(() => void) | null>(null);
	const scrollerRef = useRef<HTMLDivElement | null>(null);
	const stateRef = useRef(state);
	stateRef.current = state;

	const stickIfPinned = () => {
		if (!scrollerRef.current || !stateRef.current.scroll.pinnedToBottom) return;
		queueMicrotask(() => {
			if (scrollerRef.current && stateRef.current.scroll.pinnedToBottom) {
				scrollerRef.current.scrollTop = scrollerRef.current.scrollHeight;
			}
		});
	};

	const connectWs = (targetId: string, afterPartSeq = 0) => {
		closeWsRef.current?.();
		closeWsRef.current = openSessionWebSocket(targetId, {
			afterPartSeq,
			onStatus: (st) => setWsStatus(st),
			onEvent: (ev: SessionWsEvent) => {
				if (ev.type === "first-page") {
					setState((prev) => applyHistoryPage({ ...prev, disconnected: false }, ev.page));
					stickIfPinned();
				} else if (ev.type === "history-appended") {
					setState((prev) => applyHistoryAppended(prev, ev.entry));
					stickIfPinned();
				} else if (ev.type === "stream-part") {
					performance.mark(`roam:stream-part:${ev.partSeq}`);
					setState((prev) =>
						applyStreamPart(prev, {
							sessionId: ev.sessionId,
							turnId: ev.turnId,
							partSeq: ev.partSeq,
							kind: ev.kind,
							text: ev.text,
							done: ev.done,
						}),
					);
					stickIfPinned();
				} else if (ev.type === "session-updated") {
					setSessions((prev) => prev.map((s) => (s.id === ev.session.id ? ev.session : s)));
				}
			},
			onError: (err) => setStatusMsg(err instanceof Error ? err.message : String(err)),
		});
	};

	useMountEffect(() => {
		focusRouteHeading();
		void listSessions()
			.then((list) => {
				setSessions(list);
				const chosen = initialSessionId || list[0]?.id || "";
				if (chosen) {
					setSessionId(chosen);
					setState(createTranscriptState(chosen));
					connectWs(chosen, 0);
				}
			})
			.catch((err) => setStatusMsg(err instanceof Error ? err.message : String(err)));

		const applyHashTarget = () => {
			const target = parseEntryLink(window.location.hash);
			if (!target) return;
			const idx = resolveEntryIndex(stateRef.current.entries, target);
			if (idx >= 0) {
				const top = computeScrollOffsetForEntry(idx, ROW_HEIGHT_PX, VIEWPORT_HEIGHT_PX);
				if (scrollerRef.current) scrollerRef.current.scrollTop = top;
				setState((prev) => ({ ...prev, highlightedEntryId: target.entryId }));
			}
		};
		window.addEventListener("hashchange", applyHashTarget);

		window.__ROAM_TRANSCRIPT_BENCH__ = {
			loadEntries: (entries: readonly HistoryEntry[]) => {
				setState((prev) => ({ ...prev, entries, totalEntries: entries.length, lastCommittedSeq: entries.length }));
			},
			pushStreamPart: (part: StreamPartPayload) => {
				setState((prev) => applyStreamPart(prev, part));
				stickIfPinned();
			},
			scrollToOffset: (offsetPx: number) => {
				const el = scrollerRef.current;
				if (!el) return 0;
				el.scrollTop = offsetPx;
				setState((prev) => setScrollPosition(prev, offsetPx, el.scrollHeight, el.clientHeight || VIEWPORT_HEIGHT_PX, null));
				return el.scrollTop;
			},
			getState: () => ({
				entryCount: stateRef.current.entries.length,
				activeText: stateRef.current.activeTurn?.text ?? "",
				pinnedToBottom: stateRef.current.scroll.pinnedToBottom,
				scrollTop: scrollerRef.current?.scrollTop ?? stateRef.current.scroll.scrollTop,
				lastPartSeq: stateRef.current.activeTurn?.lastPartSeq ?? 0,
			}),
		};

		return () => {
			window.removeEventListener("hashchange", applyHashTarget);
			closeWsRef.current?.();
			delete window.__ROAM_TRANSCRIPT_BENCH__;
		};
	});

	const onScroll = (e: UIEvent<HTMLDivElement>) => {
		const el = e.currentTarget;
		const firstIdx = Math.floor(el.scrollTop / ROW_HEIGHT_PX);
		const anchorId = state.entries[firstIdx]?.entryId ?? null;
		setState((prev) => setScrollPosition(prev, el.scrollTop, el.scrollHeight, el.clientHeight || VIEWPORT_HEIGHT_PX, anchorId));
	};

	const loadOlder = async () => {
		if (!sessionId || !state.nextBeforeSeq) return;
		const page = await getSessionHistory(sessionId, { beforeSeq: state.nextBeforeSeq, limit: 50 });
		setState((prev) => applyHistoryPage(prev, page, { prepend: true, rowHeight: ROW_HEIGHT_PX }));
	};

	const activeSession = sessions.find((s) => s.id === sessionId) ?? null;
	const win = computeVirtualWindow(state.entries.length, state.scroll.scrollTop, VIEWPORT_HEIGHT_PX, ROW_HEIGHT_PX, 6);
	const visibleEntries = state.entries.slice(win.startIndex, win.endIndex);
	const canSubmit = role === "owner" || role === "admin" || role === "editor";

	return (
		<section className="roam-card" data-testid="transcript-view" data-session-id={sessionId}>
			<header>
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					Transcript {activeSession ? `— ${activeSession.name}` : ""}
				</h1>
				<div className="roam-actions">
					<span data-testid="transcript-ws-status">{wsStatus}</span>
					<span data-testid="transcript-pinned-state">{state.scroll.pinnedToBottom ? "pinned" : "anchored"}</span>
					<button
						type="button"
						className="roam-btn"
						data-testid="transcript-disconnect-btn"
						onClick={() => {
							closeWsRef.current?.();
							closeWsRef.current = null;
							setWsStatus("closed");
							setState((prev) => ({ ...prev, disconnected: true }));
						}}
					>
						Disconnect
					</button>
					<button
						type="button"
						className="roam-btn"
						data-testid="transcript-reconnect-btn"
						onClick={() => {
							if (sessionId) connectWs(sessionId, state.activeTurn?.lastPartSeq ?? 0);
						}}
					>
						Resume
					</button>
					<button type="button" className="roam-btn" data-testid="session-info-toggle" onClick={() => setInfoOpen((v) => !v)}>
						Session Info
					</button>
					{state.hasMore ? (
						<button type="button" className="roam-btn" data-testid="load-older-btn" onClick={() => void loadOlder()}>
							Load older
						</button>
					) : null}
				</div>
				{statusMsg ? <p data-testid="transcript-status-msg">{statusMsg}</p> : null}
			</header>

			<SessionInfoDrawer session={activeSession} role={role} entryCount={state.entries.length} open={infoOpen} />

			{state.errorBanner ? (
				<div className="roam-banner" role="alert" data-testid="stream-error-banner">
					{state.errorBanner}
				</div>
			) : null}

			<div
				ref={scrollerRef}
				data-testid="transcript-scroll-container"
				onScroll={onScroll}
				style={{ height: `${VIEWPORT_HEIGHT_PX}px`, overflowY: "auto", border: "1px solid #444", position: "relative" }}
			>
				<div style={{ height: `${win.topSpacerPx}px` }} />
				{visibleEntries.map((entry) => (
					<EntryRow
						key={entry.entryId}
						entry={entry}
						highlighted={state.highlightedEntryId === entry.entryId}
						onCopyLink={(id) => {
							const href = buildEntryLink({ sessionId, branchId: state.branchId, entryId: id });
							window.location.hash = href.slice(href.indexOf("#"));
						}}
					/>
				))}
				<div style={{ height: `${win.bottomSpacerPx}px` }} />
				{state.activeTurn ? <ActiveStreamCard turn={state.activeTurn} /> : null}
			</div>

			{!state.scroll.pinnedToBottom ? (
				<button
					type="button"
					className="roam-btn"
					data-testid="jump-to-bottom-btn"
					onClick={() => {
						const el = scrollerRef.current;
						if (!el) return;
						el.scrollTop = el.scrollHeight;
						setState((prev) => setScrollPosition(prev, el.scrollHeight, el.scrollHeight, el.clientHeight, null));
					}}
				>
					Jump to latest
				</button>
			) : null}

			<TranscriptComposer
				key={`${sessionId}:${state.branchId}`}
				sessionId={sessionId || "default"}
				branchId={state.branchId}
				isStreaming={state.activeTurn !== null && !state.activeTurn.done}
				canSubmit={canSubmit}
				onSend={async ({ clientId, text }) => {
					if (!sessionId) return;
					await submitSessionPrompt(sessionId, {
						prompt: text,
						submitId: clientId,
						model: activeSession?.model,
						providerUrl: initialProviderUrl || undefined,
					});
				}}
				onStop={async () => {
					if (!sessionId) return;
					await cancelSessionTurn(sessionId, "user_stop");
					setState((prev) => (prev.activeTurn ? { ...prev, activeTurn: { ...prev.activeTurn, done: true } } : prev));
				}}
			/>
		</section>
	);
}
