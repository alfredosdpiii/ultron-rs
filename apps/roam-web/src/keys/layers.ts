import { isReservedChord, normalizeChord } from "./chord.ts";

export type CommandScope = "global" | "pane" | "palette" | "modal";

export const SCOPE_RANK: Record<CommandScope, number> = {
	global: 1,
	pane: 2,
	palette: 3,
	modal: 4,
};

export type CommandDefinition = {
	readonly id: string;
	readonly title: string;
	readonly category?: string;
	readonly scope: CommandScope;
	readonly defaultChords: readonly string[];
	readonly allowInEditable?: boolean;
	readonly restricted?: boolean;
	readonly run: () => void;
};

export type KeybindingChange = {
	readonly add: readonly string[];
	readonly remove: readonly string[];
};

export type KeybindingsLayerMap = Record<string, KeybindingChange>;

export type KeybindingConflict = {
	readonly chord: string;
	readonly scope: CommandScope;
	readonly commands: readonly string[];
	readonly winner: string;
	readonly reason: string;
};

export type ResolvedBinding = {
	readonly commandId: string;
	readonly scope: CommandScope;
	readonly chords: readonly string[];
	readonly allowInEditable: boolean;
	readonly restricted: boolean;
	readonly customized: boolean;
};

export type ResolvedKeybindings = {
	readonly bindings: readonly ResolvedBinding[];
	readonly conflicts: readonly KeybindingConflict[];
};

function stripJsoncLineComment(line: string): string {
	let inString = false;
	let escaped = false;
	for (let i = 0; i < line.length; i += 1) {
		const ch = line[i];
		if (inString) {
			escaped = !escaped && ch === "\\";
			if (!escaped && ch === '"') inString = false;
			continue;
		}
		if (ch === '"') {
			inString = true;
			continue;
		}
		if (ch === "/" && line[i + 1] === "/") {
			return line.slice(0, i);
		}
	}
	return line;
}

export function stripJsoncComments(raw: string): string {
	return raw.split("\n").map(stripJsoncLineComment).join("\n");
}

export type ParseKeybindingsResult =
	| { readonly ok: true; readonly map: KeybindingsLayerMap }
	| { readonly ok: false; readonly error: string };

export function validateLayerMap(
	rawMap: Record<string, unknown>,
	opts?: { readonly restrictedCommands?: ReadonlySet<string>; readonly role?: string },
): ParseKeybindingsResult {
	const clean: KeybindingsLayerMap = {};
	for (const [commandId, entry] of Object.entries(rawMap)) {
		if (!commandId.trim()) return { ok: false, error: "command id cannot be empty" };
		if (opts?.restrictedCommands?.has(commandId) && opts.role !== "owner") {
			return { ok: false, error: `command '${commandId}' is restricted to owners` };
		}
		if (!entry || typeof entry !== "object") {
			return { ok: false, error: `entry for '${commandId}' must be an object` };
		}
		const obj = entry as { add?: unknown; remove?: unknown };
		const addRaw = Array.isArray(obj.add) ? obj.add : [];
		const remRaw = Array.isArray(obj.remove) ? obj.remove : [];
		const add: string[] = [];
		for (const item of addRaw) {
			if (typeof item !== "string") return { ok: false, error: `non-string chord in '${commandId}.add'` };
			const norm = normalizeChord(item);
			if (!norm) return { ok: false, error: `invalid chord '${item}'` };
			if (isReservedChord(norm)) return { ok: false, error: `key chord '${norm}' is reserved by the browser or OS` };
			if (!add.includes(norm)) add.push(norm);
		}
		const remove: string[] = [];
		for (const item of remRaw) {
			if (typeof item !== "string") return { ok: false, error: `non-string chord in '${commandId}.remove'` };
			const norm = normalizeChord(item);
			if (!norm) return { ok: false, error: `invalid chord '${item}'` };
			if (!remove.includes(norm)) remove.push(norm);
		}
		clean[commandId] = { add, remove };
	}
	return { ok: true, map: clean };
}

export function parseKeybindingsJson(
	raw: string,
	opts?: { readonly restrictedCommands?: ReadonlySet<string>; readonly role?: string },
): ParseKeybindingsResult {
	const stripped = stripJsoncComments(raw).trim();
	if (!stripped) return { ok: true, map: {} };
	let parsed: unknown;
	try {
		parsed = JSON.parse(stripped);
	} catch (err) {
		return { ok: false, error: err instanceof Error ? err.message : "invalid JSON" };
	}
	if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
		return { ok: false, error: "keybindings.json root must be an object" };
	}
	return validateLayerMap(parsed as Record<string, unknown>, opts);
}

export function resolveKeybindings(
	commands: readonly CommandDefinition[],
	personal: KeybindingsLayerMap,
	keybindingsJson: KeybindingsLayerMap,
): ResolvedKeybindings {
	const bindings: ResolvedBinding[] = [];
	const claims = new Map<string, { scope: CommandScope; chord: string; commands: string[] }>();

	for (const cmd of commands) {
		const chords: string[] = [];
		for (const def of cmd.defaultChords) {
			const norm = normalizeChord(def);
			if (norm && !chords.includes(norm)) chords.push(norm);
		}
		let customized = false;

		for (const layer of [personal, keybindingsJson]) {
			const change = layer[cmd.id];
			if (!change) continue;
			customized = true;
			for (const rem of change.remove) {
				const norm = normalizeChord(rem);
				if (!norm) continue;
				const idx = chords.indexOf(norm);
				if (idx !== -1) chords.splice(idx, 1);
			}
			for (const add of change.add) {
				const norm = normalizeChord(add);
				if (norm && !isReservedChord(norm) && !chords.includes(norm)) {
					chords.push(norm);
				}
			}
		}

		for (const chord of chords) {
			const key = `${cmd.scope}:${chord}`;
			const existing = claims.get(key);
			if (existing) {
				existing.commands.push(cmd.id);
			} else {
				claims.set(key, { scope: cmd.scope, chord, commands: [cmd.id] });
			}
		}

		bindings.push({
			commandId: cmd.id,
			scope: cmd.scope,
			chords,
			allowInEditable: Boolean(cmd.allowInEditable),
			restricted: Boolean(cmd.restricted),
			customized,
		});
	}

	const conflicts: KeybindingConflict[] = [];
	for (const claim of claims.values()) {
		if (claim.commands.length <= 1) continue;
		const sorted = [...claim.commands].sort();
		const winner = sorted[0];
		conflicts.push({
			chord: claim.chord,
			scope: claim.scope,
			commands: sorted,
			winner,
			reason: `Multiple commands bound to '${claim.chord}' in scope '${claim.scope}'; '${winner}' wins by deterministic lexical tie-break.`,
		});
	}

	return { bindings, conflicts };
}
