export {
	type KeyPlatform,
	type KeyboardEventLike,
	chordFromKeyboardEvent,
	detectPlatform,
	formatChordForPlatform,
	isComposingEvent,
	isEditableTarget,
	isReservedChord,
	normalizeChord,
	resolveChordForPlatform,
} from "./chord.ts";
export {
	type CommandDefinition,
	type CommandScope,
	type KeybindingChange,
	type KeybindingConflict,
	type KeybindingsLayerMap,
	type ParseKeybindingsResult,
	type ResolvedBinding,
	type ResolvedKeybindings,
	SCOPE_RANK,
	parseKeybindingsJson,
	resolveKeybindings,
	stripJsoncComments,
	validateLayerMap,
} from "./layers.ts";
export { CommandRegistry, type DispatchOutcome, type PaletteEntry, scoreCommandMatch } from "./registry.ts";
export {
	BEARER_STORAGE_KEY,
	type BindingsSnapshot,
	type PreferenceRecordDto,
	PreferencesSyncClient,
	type SyncSaveResult,
	readAndScrubBearerToken,
} from "./sync.ts";
export {
	CommandPalette,
	type CommandPaletteProps,
	KeyRecorder,
	type KeyRecorderProps,
	KeybindingsEditor,
	type KeybindingsEditorProps,
	buildRemapLayer,
} from "./palette.tsx";
export { ShellBindingsController, ShellBindingsHost, type ShellBindingsHostProps } from "./host.tsx";
