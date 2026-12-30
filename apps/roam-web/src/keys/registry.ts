import {
	type KeyPlatform,
	type KeyboardEventLike,
	chordFromKeyboardEvent,
	detectPlatform,
	isComposingEvent,
	isEditableTarget,
	normalizeChord,
} from "./chord.ts";
import {
	type CommandDefinition,
	type CommandScope,
	type KeybindingConflict,
	type KeybindingsLayerMap,
	type ResolvedBinding,
	type ResolvedKeybindings,
	SCOPE_RANK,
	resolveKeybindings,
} from "./layers.ts";

export type DispatchOutcome =
	| { readonly fired: true; readonly commandId: string; readonly scope: CommandScope; readonly chord: string }
	| {
			readonly fired: false;
			readonly reason: "composing" | "unmapped" | "editable-blocked" | "no-chord";
			readonly chord?: string;
	  };

export type PaletteEntry = {
	readonly command: CommandDefinition;
	readonly binding: ResolvedBinding;
	readonly score: number;
	readonly conflict?: KeybindingConflict;
};

export class CommandRegistry {
	private readonly commands = new Map<string, CommandDefinition>();
	private personalLayer: KeybindingsLayerMap = {};
	private jsonLayer: KeybindingsLayerMap = {};
	private activeScopes = new Set<CommandScope>(["global"]);
	private cachedResolved: ResolvedKeybindings | null = null;
	private readonly listeners = new Set<() => void>();

	subscribe(listener: () => void): () => void {
		this.listeners.add(listener);
		return () => this.listeners.delete(listener);
	}

	private notify(): void {
		this.cachedResolved = null;
		for (const listener of this.listeners) listener();
	}

	register(command: CommandDefinition): () => void {
		this.commands.set(command.id, command);
		this.notify();
		return () => {
			if (this.commands.get(command.id) === command) {
				this.commands.delete(command.id);
				this.notify();
			}
		};
	}

	registerMany(commands: readonly CommandDefinition[]): void {
		for (const cmd of commands) this.commands.set(cmd.id, cmd);
		this.notify();
	}

	list(): CommandDefinition[] {
		return [...this.commands.values()];
	}

	get(id: string): CommandDefinition | undefined {
		return this.commands.get(id);
	}

	setLayers(personal: KeybindingsLayerMap, jsonLayer: KeybindingsLayerMap): void {
		this.personalLayer = { ...personal };
		this.jsonLayer = { ...jsonLayer };
		this.notify();
	}

	getLayers(): { readonly personal: KeybindingsLayerMap; readonly jsonLayer: KeybindingsLayerMap } {
		return { personal: this.personalLayer, jsonLayer: this.jsonLayer };
	}

	setActiveScopes(scopes: Iterable<CommandScope>): void {
		this.activeScopes = new Set<CommandScope>(["global", ...scopes]);
	}

	pushScope(scope: CommandScope): void {
		this.activeScopes.add(scope);
	}

	popScope(scope: CommandScope): void {
		if (scope !== "global") this.activeScopes.delete(scope);
	}

	getResolved(): ResolvedKeybindings {
		if (!this.cachedResolved) {
			this.cachedResolved = resolveKeybindings([...this.commands.values()], this.personalLayer, this.jsonLayer);
		}
		return this.cachedResolved;
	}

	dispatchKeyEvent(
		event: KeyboardEventLike,
		opts?: { readonly platform?: KeyPlatform; readonly editableOverride?: boolean },
	): DispatchOutcome {
		if (isComposingEvent(event)) {
			return { fired: false, reason: "composing" };
		}
		const chord = chordFromKeyboardEvent(event, opts?.platform ?? detectPlatform());
		if (!chord) return { fired: false, reason: "no-chord" };

		const editable = opts?.editableOverride ?? isEditableTarget(event.target);
		const resolved = this.getResolved();

		let best: { rank: number; binding: ResolvedBinding } | null = null;
		let blockedByEditable = false;

		for (const binding of resolved.bindings) {
			if (!this.activeScopes.has(binding.scope)) continue;
			if (!binding.chords.includes(chord)) continue;
			if (editable && !binding.allowInEditable) {
				blockedByEditable = true;
				continue;
			}
			const rank = SCOPE_RANK[binding.scope];
			if (
				best === null ||
				rank > best.rank ||
				(rank === best.rank && binding.commandId.localeCompare(best.binding.commandId) < 0)
			) {
				best = { rank, binding };
			}
		}

		if (!best) {
			return {
				fired: false,
				reason: blockedByEditable ? "editable-blocked" : "unmapped",
				chord,
			};
		}

		const cmd = this.commands.get(best.binding.commandId);
		if (!cmd) return { fired: false, reason: "unmapped", chord };

		event.preventDefault?.();
		event.stopPropagation?.();
		cmd.run();
		return {
			fired: true,
			commandId: cmd.id,
			scope: best.binding.scope,
			chord,
		};
	}

	searchCommands(query: string, limit = 100): PaletteEntry[] {
		const q = query.trim().toLowerCase();
		const resolved = this.getResolved();
		const conflictByCmd = new Map<string, KeybindingConflict>();
		for (const conflict of resolved.conflicts) {
			for (const cmdId of conflict.commands) {
				if (!conflictByCmd.has(cmdId)) conflictByCmd.set(cmdId, conflict);
			}
		}

		const results: PaletteEntry[] = [];
		for (const binding of resolved.bindings) {
			const command = this.commands.get(binding.commandId);
			if (!command) continue;
			const score = q ? scoreCommandMatch(q, command.title, command.id, command.category) : 1;
			if (score <= 0) continue;
			results.push({
				command,
				binding,
				score,
				conflict: conflictByCmd.get(command.id),
			});
		}

		if (q) {
			results.sort((a, b) => b.score - a.score || a.command.title.localeCompare(b.command.title));
		}
		return results.slice(0, limit);
	}

	findChordConflicts(chord: string, scope: CommandScope, excludeCommandId?: string): string[] {
		const norm = normalizeChord(chord);
		if (!norm) return [];
		const resolved = this.getResolved();
		return resolved.bindings
			.filter((b) => b.scope === scope && b.commandId !== excludeCommandId && b.chords.includes(norm))
			.map((b) => b.commandId);
	}
}

export function scoreCommandMatch(query: string, title: string, id: string, category?: string): number {
	const t = title.toLowerCase();
	if (t.startsWith(query)) return 100;
	const idx = t.indexOf(query);
	if (idx !== -1) return 80 - Math.min(idx, 30);
	const i = id.toLowerCase();
	if (i.includes(query)) return 50;
	if (category && category.toLowerCase().includes(query)) return 40;
	let qi = 0;
	for (let ti = 0; ti < t.length && qi < query.length; ti += 1) {
		if (t[ti] === query[qi]) qi += 1;
	}
	return qi === query.length ? 20 : 0;
}
