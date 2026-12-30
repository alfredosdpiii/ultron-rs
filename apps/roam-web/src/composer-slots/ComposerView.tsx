import { Button } from "@base-ui/react/button";
import { type ChangeEvent, type DragEvent, type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { type FileScope, issueLocalGrant } from "../files/api.ts";
import { focusRouteHeading } from "../router/index.ts";
import { lookupMentions, resolveMentions } from "./api.ts";
import {
	type ActiveTrigger,
	type ExpandOutcome,
	type MentionCandidate,
	StaleCompletionGuard,
	detectMentionTrigger,
	encodeMentionToken,
	extractMentionTokens,
	insertTokenAtTrigger,
	sanitizeDisplayLabel,
} from "./tokens.ts";

declare global {
	interface Window {
		__ROAM_MENTION_SCOPE__?: FileScope;
		__ROAM_LAST_MENTION_OUTCOME__?: ExpandOutcome;
		__ROAM_MENTION_LAST_LOOKUP_MS__?: number;
	}
}

const PAGE_SIZE = 20;

export function ComposerView(): ReactNode {
	const [scope, setScope] = useState<FileScope | null>(null);
	const [draft, setDraft] = useState("");
	const [trigger, setTrigger] = useState<ActiveTrigger | null>(null);
	const [suggestions, setSuggestions] = useState<readonly MentionCandidate[]>([]);
	const [totalMatches, setTotalMatches] = useState(0);
	const [activeIndex, setActiveIndex] = useState(0);
	const [pickerOpen, setPickerOpen] = useState(false);
	const [sending, setSending] = useState(false);
	const [outcome, setOutcome] = useState<ExpandOutcome | null>(null);
	const [error, setError] = useState<string | null>(null);

	const inputRef = useRef<HTMLTextAreaElement | null>(null);
	const guardRef = useRef(new StaleCompletionGuard());
	const abortRef = useRef<AbortController | null>(null);

	useMountEffect(() => {
		focusRouteHeading();
		let alive = true;
		void issueLocalGrant()
			.then((granted) => {
				if (!alive) return;
				setScope(granted);
				window.__ROAM_MENTION_SCOPE__ = granted;
			})
			.catch((err) => {
				if (!alive) return;
				setError(err instanceof Error ? err.message : String(err));
			});
		return () => {
			alive = false;
			abortRef.current?.abort();
		};
	});

	async function runLookup(activeScope: FileScope, query: string): Promise<void> {
		abortRef.current?.abort();
		const controller = new AbortController();
		abortRef.current = controller;
		const seq = guardRef.current.nextSeq();
		const startedAt = performance.now();
		performance.mark("roam-mention-suggest-start");
		try {
			const page = await lookupMentions(
				activeScope,
				{ query, offset: 0, limit: PAGE_SIZE, seq },
				controller.signal,
			);
			if (!guardRef.current.accept(page.requestSeq)) {
				return;
			}
			setSuggestions(page.items);
			setTotalMatches(page.total);
			setActiveIndex(0);
			setPickerOpen(true);
			performance.mark("roam-mention-suggest-end");
			performance.measure("roam-mention-suggest", "roam-mention-suggest-start", "roam-mention-suggest-end");
			window.__ROAM_MENTION_LAST_LOOKUP_MS__ = performance.now() - startedAt;
		} catch (err) {
			if (err instanceof Error && err.name === "AbortError") return;
			setError(err instanceof Error ? err.message : String(err));
		}
	}

	function handleDraftChange(ev: ChangeEvent<HTMLTextAreaElement>): void {
		const nextText = ev.target.value;
		const cursor = ev.target.selectionStart ?? nextText.length;
		setDraft(nextText);
		const found = detectMentionTrigger(nextText, cursor);
		setTrigger(found);
		if (found && scope) {
			void runLookup(scope, found.query);
		} else {
			setPickerOpen(false);
		}
	}

	function pickCandidate(candidate: MentionCandidate): void {
		const activeTrigger = trigger ?? { start: draft.length, end: draft.length, query: "" };
		const { nextText, nextCursor } = insertTokenAtTrigger(draft, activeTrigger, candidate.token);
		setDraft(nextText);
		setTrigger(null);
		setPickerOpen(false);
		setSuggestions([]);
		requestAnimationFrame(() => {
			if (inputRef.current) {
				inputRef.current.focus();
				inputRef.current.setSelectionRange(nextCursor, nextCursor);
			}
		});
	}

	function handleKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>): void {
		if (!pickerOpen || suggestions.length === 0) return;
		if (ev.key === "ArrowDown") {
			ev.preventDefault();
			setActiveIndex((prev) => (prev + 1) % suggestions.length);
		} else if (ev.key === "ArrowUp") {
			ev.preventDefault();
			setActiveIndex((prev) => (prev - 1 + suggestions.length) % suggestions.length);
		} else if (ev.key === "Enter" || ev.key === "Tab") {
			ev.preventDefault();
			const selected = suggestions[activeIndex];
			if (selected) pickCandidate(selected);
		} else if (ev.key === "Escape") {
			ev.preventDefault();
			setPickerOpen(false);
		}
	}

	function handleDrop(ev: DragEvent<HTMLDivElement>): void {
		ev.preventDefault();
		const droppedPath =
			ev.dataTransfer.getData("text/x-roam-path") ||
			ev.dataTransfer.files?.[0]?.name ||
			ev.dataTransfer.getData("text/plain");
		const cleaned = droppedPath.trim();
		if (!cleaned) return;
		const token = encodeMentionToken({
			kind: "path",
			targetId: cleaned,
			displayLabel: sanitizeDisplayLabel(cleaned),
		});
		const sep = draft.length > 0 && !draft.endsWith(" ") ? " " : "";
		setDraft(`${draft}${sep}${token} `);
	}

	async function handleSend(): Promise<void> {
		if (!scope || sending) return;
		setSending(true);
		setError(null);
		try {
			const result = await resolveMentions(scope, draft);
			setOutcome(result);
			window.__ROAM_LAST_MENTION_OUTCOME__ = result;
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		} finally {
			setSending(false);
		}
	}

	const { mentions: chips } = extractMentionTokens(draft);

	return (
		<section
			className="roam-card roam-composer-view"
			data-testid="composer-view"
			onDragOver={(ev) => ev.preventDefault()}
			onDrop={handleDrop}
		>
			<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
				Composer Mentions
			</h1>

			{error ? (
				<div className="roam-banner" role="alert" data-testid="composer-error">
					<span>{error}</span>
				</div>
			) : null}

			{chips.length > 0 ? (
				<div className="roam-mention-chips" data-testid="mention-chips">
					{chips.map((chip, idx) => (
						<span
							key={`${chip.kind}:${chip.targetId}:${idx}`}
							className="roam-mention-chip"
							data-testid="mention-chip"
							data-mention-kind={chip.kind}
							data-mention-id={chip.targetId}
						>
							<span className="roam-mention-chip-label">@{chip.displayLabel}</span>
							<span className="roam-mention-chip-id">{chip.targetId}</span>
						</span>
					))}
				</div>
			) : null}

			<div className="roam-composer-input-wrap">
				<textarea
					ref={inputRef}
					className="roam-composer-input"
					data-testid="composer-input"
					rows={4}
					value={draft}
					onChange={handleDraftChange}
					onKeyDown={handleKeyDown}
					placeholder="Type @ to mention people, agents, things, or drop a file..."
					aria-label="Composer message"
				/>

				{pickerOpen ? (
					<div className="roam-mention-picker" role="listbox" data-testid="mention-picker">
						<div className="roam-mention-picker-meta" data-testid="mention-picker-meta">
							Showing {suggestions.length} of {totalMatches}
						</div>
						{suggestions.map((cand, idx) => (
							<button
								key={`${cand.kind}:${cand.targetId}`}
								type="button"
								role="option"
								aria-selected={idx === activeIndex}
								className={
									idx === activeIndex
										? "roam-mention-option roam-mention-option-active"
										: "roam-mention-option"
								}
								data-testid="mention-option"
								data-mention-kind={cand.kind}
								data-mention-id={cand.targetId}
								onMouseDown={(ev) => {
									ev.preventDefault();
									pickCandidate(cand);
								}}
								onClick={() => pickCandidate(cand)}
							>
								<span className="roam-mention-option-label">{cand.displayLabel}</span>
								<span className="roam-mention-option-meta">
									{cand.kind} · {cand.secondaryLabel ?? cand.targetId}
								</span>
							</button>
						))}
					</div>
				) : null}
			</div>

			<div className="roam-actions">
				<Button
					className="roam-btn roam-btn-primary"
					data-testid="composer-send-btn"
					disabled={!scope || sending}
					onClick={() => void handleSend()}
				>
					{sending ? "Resolving..." : "Send"}
				</Button>
			</div>

			{outcome ? (
				<div className="roam-composer-outcome" data-testid="composer-outcome">
					{outcome.refusals.length > 0 ? (
						<div className="roam-mention-refusals" role="alert" data-testid="mention-refusal-disclosure">
							<h2>Refused mentions ({outcome.refusals.length})</h2>
							<ul>
								{outcome.refusals.map((ref) => (
									<li key={`${ref.index}:${ref.targetId}`} data-refused-id={ref.targetId}>
										<strong>@{ref.displayLabel}</strong> ({ref.targetId}): {ref.reason ?? ref.code}
									</li>
								))}
							</ul>
						</div>
					) : null}
					<pre className="roam-code-preview" data-testid="composer-trace">
						{JSON.stringify(outcome.trace, null, 2)}
					</pre>
					<pre className="roam-code-preview" data-testid="composer-xml">
						{outcome.renderedXml}
					</pre>
				</div>
			) : null}
		</section>
	);
}
