import { type ChangeEvent, type ClipboardEvent, type DragEvent, type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import {
	type AttachmentItem,
	type ComposerSlotExtension,
	type ComposerState,
	DEFAULT_COMPLETIONS,
	type QueueMode,
	acceptClientSend,
	addAttachment,
	computeMobileKeyboardInset,
	createComposerState,
	draftKey,
	enqueueComposerItem,
	filterCompletions,
	formatPromptWithAttachments,
	loadPersistedDraft,
	savePersistedDraft,
	shouldSubmitOnKeyDown,
	updateAttachment,
} from "./model.ts";

export type TranscriptComposerProps = {
	readonly sessionId: string;
	readonly branchId: string;
	readonly isStreaming: boolean;
	readonly canSubmit: boolean;
	readonly extensions?: readonly ComposerSlotExtension[];
	readonly onSend: (payload: {
		readonly clientId: string;
		readonly text: string;
		readonly mode: QueueMode;
		readonly attachments: readonly AttachmentItem[];
	}) => Promise<void>;
	readonly onStop: () => Promise<void>;
	readonly onUploadImage?: (file: File) => Promise<string>;
};

const DEFAULT_EXTENSIONS: readonly ComposerSlotExtension[] = [
	{ id: "slot-cite", pluginId: "pi.transcript", label: "Cite entry", actionText: "@entry " },
	{ id: "slot-files", pluginId: "pi.files", label: "Attach file", actionText: "@files/" },
];

function ComposerErrorBanner(props: { readonly error: string | null; readonly canRetry: boolean; readonly onRetry: () => void }): ReactNode {
	if (!props.error) return null;
	return (
		<div className="roam-banner" role="alert" data-testid="composer-error-banner">
			<span>{props.error}</span>
			{props.canRetry ? (
				<button type="button" className="roam-btn" data-testid="composer-retry-btn" onClick={props.onRetry}>
					Retry
				</button>
			) : null}
		</div>
	);
}

function ComposerQueueList(props: { readonly queue: ComposerState["queue"] }): ReactNode {
	if (props.queue.length === 0) return null;
	return (
		<ol className="roam-queue" data-testid="composer-queue-list">
			{props.queue.map((item, idx) => (
				<li key={item.clientId} data-testid={`composer-queue-item-${idx}`}>
					[{item.mode}] {item.text}
				</li>
			))}
		</ol>
	);
}

function ComposerAttachmentList(props: { readonly attachments: ComposerState["attachments"] }): ReactNode {
	if (props.attachments.length === 0) return null;
	return (
		<ul className="roam-attachments" data-testid="composer-attachments">
			{props.attachments.map((att) => (
				<li key={att.id} data-testid={`composer-attachment-${att.name}`} data-status={att.status}>
					{att.name} ({att.status})
				</li>
			))}
		</ul>
	);
}

function ComposerCompletionList(props: { readonly text: string; readonly onPick: (insertText: string) => void }): ReactNode {
	const items = filterCompletions(props.text, DEFAULT_COMPLETIONS);
	if (items.length === 0) return null;
	return (
		<ul className="roam-completions" role="listbox" data-testid="composer-completions">
			{items.map((item) => (
				<li key={item.id}>
					<button type="button" data-testid={`completion-${item.id}`} onClick={() => props.onPick(item.insertText)}>
						{item.label}
					</button>
				</li>
			))}
		</ul>
	);
}

type ControlsProps = {
	readonly canSubmit: boolean;
	readonly isStreaming: boolean;
	readonly mode: QueueMode;
	readonly extensions: readonly ComposerSlotExtension[];
	readonly onModeChange: (next: QueueMode) => void;
	readonly onPickFile: () => void;
	readonly onExtensionClick: (text: string) => void;
	readonly onStop: () => void;
	readonly onSend: () => void;
};

function ComposerControls(props: ControlsProps): ReactNode {
	return (
		<div className="roam-composer-controls">
			<button type="button" className="roam-btn" data-testid="composer-attach-btn" disabled={!props.canSubmit} onClick={props.onPickFile}>
				Attach image
			</button>
			<select
				aria-label="Queue mode"
				data-testid="composer-queue-mode"
				value={props.mode}
				onChange={(e) => props.onModeChange(e.target.value === "steer" ? "steer" : "follow-up")}
			>
				<option value="follow-up">Follow-up (FIFO)</option>
				<option value="steer">Steer next</option>
			</select>
			<div className="roam-extension-slots" data-testid="composer-extension-slots">
				{props.extensions.map((ext) => (
					<button
						key={ext.id}
						type="button"
						className="roam-btn"
						data-testid={`composer-slot-${ext.id}`}
						disabled={!props.canSubmit}
						onClick={() => props.onExtensionClick(ext.actionText ?? "")}
					>
						{ext.label}
					</button>
				))}
			</div>
			{props.isStreaming ? (
				<button type="button" className="roam-btn" data-testid="composer-stop-btn" onClick={props.onStop}>
					Stop
				</button>
			) : null}
			<button type="button" className="roam-btn" data-testid="composer-send-btn" disabled={!props.canSubmit} onClick={props.onSend}>
				Send
			</button>
		</div>
	);
}

export function TranscriptComposer(props: TranscriptComposerProps): ReactNode {
	const key = draftKey(props.sessionId, props.branchId);
	const [state, setState] = useState<ComposerState>(() => {
		const saved = loadPersistedDraft(globalThis.localStorage, key);
		return createComposerState(props.sessionId, props.branchId, saved?.text ?? "");
	});
	const [mode, setMode] = useState<QueueMode>("follow-up");
	const seqRef = useRef(0);
	const fileInputRef = useRef<HTMLInputElement | null>(null);

	useMountEffect(() => {
		const vv = globalThis.visualViewport;
		if (!vv) return;
		const onResize = () => {
			const inset = computeMobileKeyboardInset(window.innerHeight, vv.height, vv.offsetTop);
			setState((prev) => (prev.mobileKeyboardInsetPx === inset ? prev : { ...prev, mobileKeyboardInsetPx: inset }));
		};
		vv.addEventListener("resize", onResize);
		return () => vv.removeEventListener("resize", onResize);
	});

	const updateText = (nextText: string) => {
		setState((prev) => {
			const nextVersion = prev.draftVersion + 1;
			savePersistedDraft(globalThis.localStorage, { key, text: nextText, updatedAtMs: Date.now(), version: nextVersion });
			return { ...prev, text: nextText, draftVersion: nextVersion };
		});
	};

	const handleFiles = (files: FileList) => {
		for (const file of Array.from(files)) {
			seqRef.current += 1;
			const id = `att-${Date.now()}-${seqRef.current}`;
			const item: AttachmentItem = {
				id,
				name: file.name || `image-${seqRef.current}.png`,
				mimeType: file.type || "image/png",
				sizeBytes: file.size,
				status: props.onUploadImage ? "uploading" : "uploaded",
				uploadRef: props.onUploadImage ? undefined : `upload://${id}/${file.name || "image.png"}`,
			};
			setState((prev) => addAttachment(prev, item));
			if (props.onUploadImage) {
				void props.onUploadImage(file)
					.then((ref) => setState((prev) => updateAttachment(prev, id, { status: "uploaded", uploadRef: ref })))
					.catch((err) =>
						setState((prev) => updateAttachment(prev, id, { status: "error", error: err instanceof Error ? err.message : String(err) })),
					);
			}
		}
	};

	const submitPrompt = async (explicitText?: string) => {
		if (!props.canSubmit) return;
		const body = (explicitText ?? state.text).trim();
		if (!body && state.attachments.length === 0) return;
		seqRef.current += 1;
		const clientId = `send-${props.sessionId}-${seqRef.current}`;
		const guard = acceptClientSend(state, clientId);
		if (!guard.accepted) return;
		const sendText = formatPromptWithAttachments(body, state.attachments);
		const cleared: ComposerState = { ...guard.state, text: "", attachments: [], lastError: null };
		setState((prev) =>
			props.isStreaming
				? enqueueComposerItem({ ...cleared, queue: prev.queue }, { clientId, text: sendText, mode, attachments: state.attachments })
				: cleared,
		);
		savePersistedDraft(globalThis.localStorage, { key, text: "", updatedAtMs: Date.now(), version: state.draftVersion + 1 });
		try {
			await props.onSend({ clientId, text: sendText, mode, attachments: state.attachments });
		} catch (err) {
			setState((prev) => ({ ...prev, lastFailedPrompt: sendText, lastError: err instanceof Error ? err.message : String(err) }));
		}
	};

	const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
		if (
			shouldSubmitOnKeyDown({
				key: e.key,
				shiftKey: e.shiftKey,
				ctrlKey: e.ctrlKey,
				metaKey: e.metaKey,
				isComposing: e.nativeEvent.isComposing,
				keyCode: e.keyCode,
				composerIsComposing: state.isComposing,
			})
		) {
			e.preventDefault();
			void submitPrompt();
		}
	};

	return (
		<section
			className="roam-composer"
			data-testid="transcript-composer"
			style={{ paddingBottom: `${state.mobileKeyboardInsetPx}px` }}
			onDragOver={(e: DragEvent<HTMLDivElement>) => e.preventDefault()}
			onDrop={(e: DragEvent<HTMLDivElement>) => {
				e.preventDefault();
				if (e.dataTransfer?.files?.length) handleFiles(e.dataTransfer.files);
			}}
		>
			<ComposerErrorBanner
				error={state.lastError}
				canRetry={state.lastFailedPrompt !== null}
				onRetry={() => void submitPrompt(state.lastFailedPrompt ?? undefined)}
			/>
			<ComposerQueueList queue={state.queue} />
			<ComposerAttachmentList attachments={state.attachments} />
			<ComposerCompletionList
				text={state.text}
				onPick={(ins) => updateText(state.text.replace(/(?:^|\s)[/@][a-zA-Z0-9._-]*$/, ` ${ins}`).trimStart())}
			/>
			<textarea
				aria-label="Message composer"
				data-testid="composer-textarea"
				disabled={!props.canSubmit}
				placeholder={props.canSubmit ? "Write a message, /command, or @mention..." : "Read-only viewer"}
				value={state.text}
				onChange={(e) => updateText(e.target.value)}
				onKeyDown={onKeyDown}
				onPaste={(e: ClipboardEvent<HTMLTextAreaElement>) => {
					if (e.clipboardData?.files?.length) handleFiles(e.clipboardData.files);
				}}
				onCompositionStart={() => setState((prev) => ({ ...prev, isComposing: true }))}
				onCompositionEnd={() => setState((prev) => ({ ...prev, isComposing: false }))}
				rows={3}
			/>
			<input
				ref={fileInputRef}
				type="file"
				accept="image/*"
				data-testid="composer-file-input"
				onChange={(e: ChangeEvent<HTMLInputElement>) => {
					if (e.target.files?.length) handleFiles(e.target.files);
					e.target.value = "";
				}}
				style={{ display: "none" }}
			/>
			<ComposerControls
				canSubmit={props.canSubmit}
				isStreaming={props.isStreaming}
				mode={mode}
				extensions={props.extensions ?? DEFAULT_EXTENSIONS}
				onModeChange={setMode}
				onPickFile={() => fileInputRef.current?.click()}
				onExtensionClick={(t) => updateText(`${state.text}${t}`)}
				onStop={() => void props.onStop()}
				onSend={() => void submitPrompt()}
			/>
		</section>
	);
}
