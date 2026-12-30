import { Button } from "@base-ui/react/button";
import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import {
	type KeyPlatform,
	chordFromKeyboardEvent,
	detectPlatform,
	formatChordForPlatform,
	isReservedChord,
} from "./chord.ts";
import { type KeybindingsLayerMap, parseKeybindingsJson } from "./layers.ts";
import type { CommandRegistry, PaletteEntry } from "./registry.ts";

export type CommandPaletteProps = {
	readonly registry: CommandRegistry;
	readonly open: boolean;
	readonly onClose: () => void;
	readonly platform?: KeyPlatform;
};

function useRegistryResolved(registry: CommandRegistry) {
	return useSyncExternalStore(
		(cb) => registry.subscribe(cb),
		() => registry.getResolved(),
		() => registry.getResolved(),
	);
}

function recordPalettePopulatedMark(): void {
	if (typeof performance === "undefined" || !performance.mark) return;
	performance.mark("roam:palette:populated");
	if (performance.getEntriesByName("roam:palette:keydown").length > 0) {
		performance.measure("roam:palette:open", "roam:palette:keydown", "roam:palette:populated");
	}
}

type PaletteRowProps = {
	readonly entry: PaletteEntry;
	readonly selected: boolean;
	readonly platform: KeyPlatform;
	readonly onHover: () => void;
	readonly onSelect: () => void;
};

function PaletteRow(props: PaletteRowProps): ReactNode {
	const { entry } = props;
	return (
		<li
			role="option"
			aria-selected={props.selected}
			className={`roam-palette-item${props.selected ? " is-selected" : ""}`}
			data-testid={`palette-item-${entry.command.id}`}
			onMouseEnter={props.onHover}
			onClick={props.onSelect}
		>
			<span className="roam-palette-title">{entry.command.title}</span>
			<span className="roam-palette-right">
				{entry.conflict ? (
					<span className="roam-conflict-badge" title={entry.conflict.reason} data-testid="palette-conflict-badge">
						Conflict: {entry.conflict.winner} wins
					</span>
				) : null}
				{entry.binding.chords.map((c) => (
					<kbd key={c} className="roam-kbd">
						{formatChordForPlatform(c, props.platform)}
					</kbd>
				))}
			</span>
		</li>
	);
}

function OpenCommandPalette(props: {
	readonly registry: CommandRegistry;
	readonly onClose: () => void;
	readonly platform: KeyPlatform;
}): ReactNode {
	const resolved = useRegistryResolved(props.registry);
	const [query, setQuery] = useState("");
	const [selectedIdx, setSelectedIdx] = useState(0);
	const inputRef = useRef<HTMLInputElement | null>(null);

	useMountEffect(() => {
		props.registry.pushScope("palette");
		inputRef.current?.focus();
		recordPalettePopulatedMark();
		return () => props.registry.popScope("palette");
	});

	const entries = useMemo(() => props.registry.searchCommands(query, 80), [props.registry, query, resolved]);
	const boundedIdx = entries.length === 0 ? 0 : Math.min(selectedIdx, entries.length - 1);

	const handleKeyDown = (ev: ReactKeyboardEvent<HTMLInputElement>): void => {
		if (ev.key === "Escape") {
			ev.preventDefault();
			props.onClose();
		} else if (ev.key === "ArrowDown" && entries.length > 0) {
			ev.preventDefault();
			setSelectedIdx((i) => (i + 1) % entries.length);
		} else if (ev.key === "ArrowUp" && entries.length > 0) {
			ev.preventDefault();
			setSelectedIdx((i) => (i - 1 + entries.length) % entries.length);
		} else if (ev.key === "Enter" && entries[boundedIdx]) {
			ev.preventDefault();
			const target = entries[boundedIdx].command;
			props.onClose();
			target.run();
		}
	};

	return (
		<div className="roam-modal-backdrop" role="dialog" aria-modal="true" aria-label="Command palette" data-testid="command-palette">
			<div className="roam-palette-panel">
				<div className="roam-palette-header">
					<input
						ref={inputRef}
						className="roam-palette-input"
						type="search"
						placeholder="Type a command..."
						aria-label="Filter commands"
						data-testid="palette-search-input"
						value={query}
						onChange={(e) => {
							setQuery(e.target.value);
							setSelectedIdx(0);
						}}
						onKeyDown={handleKeyDown}
					/>
					<Button className="roam-btn" data-testid="palette-close-btn" onClick={props.onClose}>
						Close
					</Button>
				</div>
				<div className="roam-palette-meta" data-testid="palette-count">
					{entries.length} of {resolved.bindings.length} commands
				</div>
				<ul className="roam-palette-list" role="listbox" data-testid="palette-list">
					{entries.map((entry, idx) => (
						<PaletteRow
							key={entry.command.id}
							entry={entry}
							selected={idx === boundedIdx}
							platform={props.platform}
							onHover={() => setSelectedIdx(idx)}
							onSelect={() => {
								props.onClose();
								entry.command.run();
							}}
						/>
					))}
				</ul>
			</div>
		</div>
	);
}

export function CommandPalette({ registry, open, onClose, platform }: CommandPaletteProps): ReactNode {
	if (!open) return null;
	return <OpenCommandPalette registry={registry} onClose={onClose} platform={platform ?? detectPlatform()} />;
}

export type KeyRecorderProps = {
	readonly commandId: string;
	readonly onRecord: (chord: string) => void;
	readonly platform?: KeyPlatform;
};

export function KeyRecorder(props: KeyRecorderProps): ReactNode {
	const resolvedPlatform = props.platform ?? detectPlatform();
	const [recording, setRecording] = useState(false);
	const [error, setError] = useState<string | null>(null);

	const onKeyDown = (ev: ReactKeyboardEvent<HTMLButtonElement>): void => {
		if (!recording) return;
		ev.preventDefault();
		ev.stopPropagation();
		if (ev.key === "Escape") {
			setRecording(false);
			setError(null);
			return;
		}
		const chord = chordFromKeyboardEvent(ev.nativeEvent, resolvedPlatform);
		if (!chord) return;
		if (isReservedChord(chord)) {
			setError(`'${chord}' is reserved by the browser or OS.`);
			return;
		}
		setRecording(false);
		setError(null);
		props.onRecord(chord);
	};

	return (
		<span className="roam-recorder-wrap">
			<Button
				className="roam-btn"
				data-testid={`record-key-${props.commandId}`}
				onClick={() => {
					setRecording((r) => !r);
					setError(null);
				}}
				onKeyDown={onKeyDown}
			>
				{recording ? "Press key..." : "Record key"}
			</Button>
			{error ? (
				<span className="roam-inline-error" role="alert" data-testid={`record-error-${props.commandId}`}>
					{error}
				</span>
			) : null}
		</span>
	);
}

export type KeybindingsEditorProps = {
	readonly registry: CommandRegistry;
	readonly keybindingsJsonRaw: string;
	readonly onRemapCommand: (commandId: string, newChord: string) => Promise<void>;
	readonly onResetCommand: (commandId: string) => Promise<void>;
	readonly onResetAll: () => Promise<void>;
	readonly onSaveJson: (raw: string) => Promise<string | null>;
	readonly platform?: KeyPlatform;
};

function KeybindingsJsonPanel(props: {
	readonly initialRaw: string;
	readonly onSaveJson: (raw: string) => Promise<string | null>;
}): ReactNode {
	const [jsonDraft, setJsonDraft] = useState(props.initialRaw || "{\n}\n");
	const [jsonStatus, setJsonStatus] = useState<string | null>(null);

	const handleSaveJson = async (): Promise<void> => {
		const check = parseKeybindingsJson(jsonDraft);
		if (!check.ok) {
			setJsonStatus(`Invalid keybindings.json: ${check.error}`);
			return;
		}
		const err = await props.onSaveJson(jsonDraft);
		setJsonStatus(err ? `Save failed: ${err}` : "Saved keybindings.json");
	};

	return (
		<div className="roam-json-editor" data-testid="keybindings-json-panel">
			<textarea
				className="roam-json-textarea"
				rows={8}
				aria-label="keybindings.json"
				data-testid="keybindings-json-textarea"
				value={jsonDraft}
				onChange={(e) => setJsonDraft(e.target.value)}
			/>
			<div className="roam-actions">
				<Button className="roam-btn roam-btn-primary" data-testid="save-json-keys-btn" onClick={() => void handleSaveJson()}>
					Save keybindings.json
				</Button>
				{jsonStatus ? <span data-testid="json-save-status">{jsonStatus}</span> : null}
			</div>
		</div>
	);
}

export function KeybindingsEditor(props: KeybindingsEditorProps): ReactNode {
	const resolvedPlatform = props.platform ?? detectPlatform();
	const resolved = useRegistryResolved(props.registry);
	const [showJson, setShowJson] = useState(false);

	return (
		<div className="roam-keys-editor" data-testid="keybindings-editor">
			<div className="roam-keys-toolbar">
				<Button className="roam-btn" data-testid="toggle-json-editor-btn" onClick={() => setShowJson((s) => !s)}>
					{showJson ? "Visual editor" : "Edit keybindings.json"}
				</Button>
				<Button className="roam-btn" data-testid="reset-all-keys-btn" onClick={() => void props.onResetAll()}>
					Reset all to default
				</Button>
			</div>

			{resolved.conflicts.length > 0 ? (
				<div className="roam-conflict-panel" role="status" data-testid="keybindings-conflicts">
					<strong>Keybinding conflicts</strong>
					<ul>
						{resolved.conflicts.map((c) => (
							<li key={`${c.scope}:${c.chord}`}>{c.reason}</li>
						))}
					</ul>
				</div>
			) : null}

			{showJson ? (
				<KeybindingsJsonPanel key={props.keybindingsJsonRaw} initialRaw={props.keybindingsJsonRaw} onSaveJson={props.onSaveJson} />
			) : (
				<div className="roam-keys-table" data-testid="keybindings-rows">
					{resolved.bindings.slice(0, 30).map((binding) => {
						const cmd = props.registry.get(binding.commandId);
						if (!cmd) return null;
						return (
							<div key={binding.commandId} className="roam-keys-row" data-testid={`key-row-${binding.commandId}`}>
								<div>
									<div className="roam-keys-cmd-title">{cmd.title}</div>
									<div className="roam-keys-cmd-meta">
										{cmd.id} ({binding.scope})
									</div>
								</div>
								<div className="roam-keys-controls">
									{binding.chords.length === 0 ? (
										<span className="roam-muted">Unbound</span>
									) : (
										binding.chords.map((c) => (
											<kbd key={c} className="roam-kbd" data-testid={`kbd-${binding.commandId}`}>
												{formatChordForPlatform(c, resolvedPlatform)}
											</kbd>
										))
									)}
									<KeyRecorder
										commandId={binding.commandId}
										platform={resolvedPlatform}
										onRecord={(chord) => void props.onRemapCommand(binding.commandId, chord)}
									/>
									{binding.customized ? (
										<Button
											className="roam-btn"
											data-testid={`reset-key-${binding.commandId}`}
											onClick={() => void props.onResetCommand(binding.commandId)}
										>
											Reset
										</Button>
									) : null}
								</div>
							</div>
						);
					})}
				</div>
			)}
		</div>
	);
}

export function buildRemapLayer(
	currentPersonal: KeybindingsLayerMap,
	commandId: string,
	defaultChords: readonly string[],
	newChord: string,
): KeybindingsLayerMap {
	return {
		...currentPersonal,
		[commandId]: {
			add: [newChord],
			remove: [...defaultChords],
		},
	};
}
