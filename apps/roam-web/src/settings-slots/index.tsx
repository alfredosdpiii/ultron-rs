import { Button } from "@base-ui/react/button";
import { type ReactNode, useState, useSyncExternalStore } from "react";

export type PreferenceRowSlot = {
	readonly id: string;
	readonly group: string;
	readonly title: string;
	readonly description?: string;
	readonly renderControl: () => ReactNode;
};

export type SettingsSectionSlot = {
	readonly id: string;
	readonly title: string;
	readonly order: number;
	readonly render: () => ReactNode;
};

type SettingsSnapshot = {
	readonly rows: readonly PreferenceRowSlot[];
	readonly sections: readonly SettingsSectionSlot[];
};

export class SettingsSlotRegistry {
	private readonly rows = new Map<string, PreferenceRowSlot>();
	private readonly sections = new Map<string, SettingsSectionSlot>();
	private readonly listeners = new Set<() => void>();
	private snapshot: SettingsSnapshot = { rows: [], sections: [] };

	subscribe(listener: () => void): () => void {
		this.listeners.add(listener);
		return () => this.listeners.delete(listener);
	}

	private notify(): void {
		this.snapshot = {
			rows: [...this.rows.values()].sort((a, b) => a.group.localeCompare(b.group) || a.title.localeCompare(b.title)),
			sections: [...this.sections.values()].sort((a, b) => a.order - b.order || a.title.localeCompare(b.title)),
		};
		for (const listener of this.listeners) listener();
	}

	getSnapshot(): SettingsSnapshot {
		return this.snapshot;
	}

	registerPreferenceRow(row: PreferenceRowSlot): () => void {
		this.rows.set(row.id, row);
		this.notify();
		return () => {
			if (this.rows.get(row.id) === row) {
				this.rows.delete(row.id);
				this.notify();
			}
		};
	}

	registerSection(section: SettingsSectionSlot): () => void {
		this.sections.set(section.id, section);
		this.notify();
		return () => {
			if (this.sections.get(section.id) === section) {
				this.sections.delete(section.id);
				this.notify();
			}
		};
	}

	listRows(): readonly PreferenceRowSlot[] {
		return this.snapshot.rows;
	}

	listSections(): readonly SettingsSectionSlot[] {
		return this.snapshot.sections;
	}
}

export type SettingsPanelProps = {
	readonly slots: SettingsSlotRegistry;
	readonly open: boolean;
	readonly onClose: () => void;
};

export function SettingsPanel(props: SettingsPanelProps): ReactNode {
	const snap = useSyncExternalStore(
		(cb) => props.slots.subscribe(cb),
		() => props.slots.getSnapshot(),
		() => props.slots.getSnapshot(),
	);
	const [activeTab, setActiveTab] = useState<string>("preferences");

	if (!props.open) return null;

	const activeSection = snap.sections.find((s) => s.id === activeTab);

	return (
		<div className="roam-modal-backdrop" role="dialog" aria-modal="true" aria-label="Your settings" data-testid="settings-modal">
			<div className="roam-settings-panel">
				<div className="roam-palette-header">
					<h2>Your settings</h2>
					<Button className="roam-btn" data-testid="settings-close-btn" onClick={props.onClose}>
						Close
					</Button>
				</div>
				<div className="roam-settings-tabs" role="tablist">
					<Button
						className={`roam-btn${activeTab === "preferences" ? " roam-btn-primary" : ""}`}
						data-testid="settings-tab-preferences"
						onClick={() => setActiveTab("preferences")}
					>
						Preferences
					</Button>
					{snap.sections.map((section) => (
						<Button
							key={section.id}
							className={`roam-btn${activeTab === section.id ? " roam-btn-primary" : ""}`}
							data-testid={`settings-tab-${section.id}`}
							onClick={() => setActiveTab(section.id)}
						>
							{section.title}
						</Button>
					))}
				</div>
				<div className="roam-settings-body">
					{activeSection ? (
						activeSection.render()
					) : (
						<div className="roam-pref-rows" data-testid="settings-preferences-rows">
							{snap.rows.map((row) => (
								<div key={row.id} className="roam-keys-row" data-testid={`pref-row-${row.id}`}>
									<div>
										<div className="roam-keys-cmd-title">{row.title}</div>
										{row.description ? <div className="roam-keys-cmd-meta">{row.description}</div> : null}
									</div>
									<div>{row.renderControl()}</div>
								</div>
							))}
						</div>
					)}
				</div>
			</div>
		</div>
	);
}
