import { Button } from "@base-ui/react/button";
import { type ReactNode, useState, useSyncExternalStore } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { SettingsPanel, SettingsSlotRegistry } from "../settings-slots/index.tsx";
import type { KeybindingsLayerMap } from "./layers.ts";
import { CommandPalette, KeybindingsEditor, buildRemapLayer } from "./palette.tsx";
import { CommandRegistry } from "./registry.ts";
import { PreferencesSyncClient } from "./sync.ts";

export type ShellBindingsHostProps = {
	readonly onNavigateHome: () => void;
};

type HostUiState = {
	readonly paletteOpen: boolean;
	readonly settingsOpen: boolean;
	readonly actionCount: number;
	readonly lastAction: string;
	readonly themeMode: string;
	readonly jsonRaw: string;
};

declare global {
	interface Window {
		__ROAM_COMMANDS__?: CommandRegistry;
		__ROAM_PREFS_SYNC__?: PreferencesSyncClient;
		__ROAM_SETTINGS_SLOTS__?: SettingsSlotRegistry;
		__ROAM_ACTION_LOG__?: string[];
	}
}

export class ShellBindingsController {
	readonly registry = new CommandRegistry();
	readonly sync = new PreferencesSyncClient();
	readonly slots = new SettingsSlotRegistry();
	private readonly listeners = new Set<() => void>();
	private personalRev = 0;
	private jsonRev = 0;
	private readonly actionLog: string[] = [];
	private ui: HostUiState = {
		paletteOpen: false,
		settingsOpen: false,
		actionCount: 0,
		lastAction: "none",
		themeMode: "system",
		jsonRaw: "{\n}\n",
	};

	subscribe(listener: () => void): () => void {
		this.listeners.add(listener);
		return () => this.listeners.delete(listener);
	}

	getUi(): HostUiState {
		return this.ui;
	}

	private updateUi(patch: Partial<HostUiState>): void {
		this.ui = { ...this.ui, ...patch };
		for (const listener of this.listeners) listener();
	}

	openPalette(): void {
		if (typeof performance !== "undefined" && performance.mark) {
			performance.mark("roam:palette:keydown");
		}
		this.updateUi({ paletteOpen: true });
	}

	closePalette(): void {
		this.updateUi({ paletteOpen: false });
	}

	openSettings(): void {
		this.updateUi({ settingsOpen: true });
	}

	closeSettings(): void {
		this.updateUi({ settingsOpen: false });
	}

	recordAction(id: string): void {
		this.actionLog.push(id);
		window.__ROAM_ACTION_LOG__ = this.actionLog;
		this.updateUi({ actionCount: this.ui.actionCount + 1, lastAction: id });
	}

	setThemeMode(mode: string): void {
		this.updateUi({ themeMode: mode });
		void this.sync.savePreference("pi.chrome", "theme", { mode, highContrast: false });
	}

	async refreshFromServer(): Promise<void> {
		if (!this.sync.hasToken()) return;
		const res = await this.sync.loadBindings();
		if (res.ok) {
			this.personalRev = res.data.personalRevision;
			this.jsonRev = res.data.keybindingsJsonRevision;
			this.updateUi({ jsonRaw: res.data.keybindingsJsonRaw || "{\n}\n" });
			this.registry.setLayers(res.data.personal, res.data.keybindingsJson);
		}
		const prefs = await this.sync.loadPreferences();
		if (!prefs.ok) return;
		const themeRec = prefs.data.find((r) => r.namespace === "pi.chrome" && r.key === "theme");
		const mode = (themeRec?.value as { mode?: string } | undefined)?.mode;
		if (mode) this.updateUi({ themeMode: mode });
	}

	async remapCommand(commandId: string, newChord: string): Promise<void> {
		const cmd = this.registry.get(commandId);
		const { personal, jsonLayer } = this.registry.getLayers();
		const nextPersonal: KeybindingsLayerMap = buildRemapLayer(personal, commandId, cmd?.defaultChords ?? [], newChord);
		this.registry.setLayers(nextPersonal, jsonLayer);
		if (!this.sync.hasToken()) return;
		const res = await this.sync.savePersonalBindings(nextPersonal, this.personalRev);
		if (res.ok) {
			this.personalRev = res.data.personalRevision;
			this.registry.setLayers(res.data.personal, jsonLayer);
		}
	}

	async resetCommand(commandId: string): Promise<void> {
		const { personal, jsonLayer } = this.registry.getLayers();
		const nextPersonal = { ...personal };
		delete nextPersonal[commandId];
		this.registry.setLayers(nextPersonal, jsonLayer);
		if (this.sync.hasToken()) {
			await this.sync.resetBindings(commandId);
			await this.refreshFromServer();
		}
	}

	async resetAll(): Promise<void> {
		const empty: KeybindingsLayerMap = {};
		this.registry.setLayers(empty, empty);
		if (this.sync.hasToken()) {
			await this.sync.resetBindings();
			await this.refreshFromServer();
		}
	}

	async saveJson(raw: string): Promise<string | null> {
		if (!this.sync.hasToken()) return "sign in required to persist keybindings.json";
		const res = await this.sync.saveKeybindingsJson(raw, this.jsonRev);
		if (!res.ok) return res.error;
		this.jsonRev = res.data.keybindingsJsonRevision;
		this.updateUi({ jsonRaw: raw });
		const { personal } = this.registry.getLayers();
		this.registry.setLayers(personal, res.data.keybindingsJson);
		return null;
	}

	mount(onNavigateHome: () => void): () => void {
		window.__ROAM_COMMANDS__ = this.registry;
		window.__ROAM_PREFS_SYNC__ = this.sync;
		window.__ROAM_SETTINGS_SLOTS__ = this.slots;
		window.__ROAM_ACTION_LOG__ = this.actionLog;

		this.registry.registerMany([
			{
				id: "pi.commands.palette",
				title: "Open command palette",
				category: "Commands",
				scope: "global",
				defaultChords: ["mod+k"],
				allowInEditable: true,
				run: () => this.updateUi({ paletteOpen: !this.ui.paletteOpen }),
			},
			{
				id: "pi.preferences.open",
				title: "Open your settings",
				category: "Preferences",
				scope: "global",
				defaultChords: ["mod+,"],
				allowInEditable: false,
				run: () => this.openSettings(),
			},
			{
				id: "pi.commands.quick-action",
				title: "Run quick action",
				category: "Commands",
				scope: "global",
				defaultChords: ["alt+p"],
				allowInEditable: false,
				run: () => this.recordAction("pi.commands.quick-action"),
			},
			{
				id: "pi.navigation.home",
				title: "Go to Home",
				category: "Navigation",
				scope: "global",
				defaultChords: ["alt+h"],
				allowInEditable: false,
				run: () => {
					this.recordAction("pi.navigation.home");
					onNavigateHome();
				},
			},
			{
				id: "pi.modal.close",
				title: "Close modal",
				category: "Navigation",
				scope: "modal",
				defaultChords: ["escape"],
				allowInEditable: true,
				run: () => this.updateUi({ paletteOpen: false, settingsOpen: false }),
			},
		]);

		const unsubRow = this.slots.registerPreferenceRow({
			id: "pi.chrome.theme",
			group: "Appearance",
			title: "Theme",
			description: "System, Light, or Dark appearance",
			renderControl: () => (
				<select
					aria-label="Theme"
					data-testid="pref-theme-select"
					value={this.ui.themeMode}
					onChange={(e) => this.setThemeMode(e.target.value)}
				>
					<option value="system">System</option>
					<option value="light">Light</option>
					<option value="dark">Dark</option>
				</select>
			),
		});

		const unsubSection = this.slots.registerSection({
			id: "keyboard-shortcuts",
			title: "Keyboard shortcuts",
			order: 10,
			render: () => (
				<KeybindingsEditor
					registry={this.registry}
					keybindingsJsonRaw={this.ui.jsonRaw}
					onRemapCommand={(id, chord) => this.remapCommand(id, chord)}
					onResetCommand={(id) => this.resetCommand(id)}
					onResetAll={() => this.resetAll()}
					onSaveJson={(raw) => this.saveJson(raw)}
				/>
			),
		});

		const onKeyDown = (ev: KeyboardEvent): void => {
			if (typeof performance !== "undefined" && performance.mark) {
				performance.mark("roam:palette:keydown");
			}
			this.registry.dispatchKeyEvent(ev);
		};
		window.addEventListener("keydown", onKeyDown);
		const unsubSync = this.sync.subscribeCrossTab(() => void this.refreshFromServer());
		void this.refreshFromServer();

		return () => {
			window.removeEventListener("keydown", onKeyDown);
			unsubSync();
			unsubRow();
			unsubSection();
			this.sync.dispose();
		};
	}
}

export function ShellBindingsHost(props: ShellBindingsHostProps): ReactNode {
	const [controller] = useState(() => new ShellBindingsController());
	const ui = useSyncExternalStore(
		(cb) => controller.subscribe(cb),
		() => controller.getUi(),
		() => controller.getUi(),
	);

	useMountEffect(() => controller.mount(props.onNavigateHome));

	return (
		<>
			<div className="roam-bindings-bar" data-testid="bindings-bar">
				<Button className="roam-btn" data-testid="open-palette-btn" onClick={() => controller.openPalette()}>
					Commands
				</Button>
				<Button className="roam-btn" data-testid="open-settings-btn" onClick={() => controller.openSettings()}>
					Settings
				</Button>
				<textarea
					className="roam-composer-input"
					rows={1}
					aria-label="Composer fixture"
					placeholder="Type here..."
					data-testid="composer-input"
				/>
				<span className="roam-action-readout" data-testid="action-fire-count" data-last-action={ui.lastAction}>
					Actions: {ui.actionCount}
				</span>
			</div>
			<CommandPalette registry={controller.registry} open={ui.paletteOpen} onClose={() => controller.closePalette()} />
			<SettingsPanel slots={controller.slots} open={ui.settingsOpen} onClose={() => controller.closeSettings()} />
		</>
	);
}
