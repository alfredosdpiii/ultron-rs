import { Button } from "@base-ui/react/button";
import { type ReactNode, useMemo, useState } from "react";
import {
	type ModelCatalogEntry,
	type ProviderKindDescriptor,
	filterProviderModels,
	formatModelCost,
	listCapabilityBadges,
	windowProviderModels,
} from "./model.ts";

type FilterState = {
	readonly query: string;
	readonly kind: string;
	readonly offset: number;
};

const INITIAL_FILTER: FilterState = { query: "", kind: "", offset: 0 };

function ModelRow({
	entry,
	selected,
	onSelect,
}: {
	readonly entry: ModelCatalogEntry;
	readonly selected: boolean;
	readonly onSelect: (modelId: string) => Promise<void>;
}): ReactNode {
	const handleClick = (): void => {
		void onSelect(entry.id);
	};
	return (
		<div
			className="roam-actions"
			data-testid="provider-model-row"
			data-model-id={entry.id}
			data-selected={selected ? "true" : "false"}
		>
			<span>
				<strong>{entry.displayName}</strong> ({entry.id}) · {entry.providerKind} · {entry.contextWindow.toLocaleString()} ctx
			</span>
			<span data-testid="provider-model-cost">{formatModelCost(entry.cost)}</span>
			<span data-testid="provider-model-caps">{listCapabilityBadges(entry.capabilities).join(", ")}</span>
			<Button className="roam-btn" data-testid={`provider-select-model-${entry.id}`} onClick={handleClick}>
				{selected ? "Selected" : "Select"}
			</Button>
		</div>
	);
}

export function ModelPickerCard({
	kinds,
	catalog,
	selectedModelId,
	onSelectModel,
}: {
	readonly kinds: readonly ProviderKindDescriptor[];
	readonly catalog: readonly ModelCatalogEntry[];
	readonly selectedModelId: string | null;
	readonly onSelectModel: (modelId: string) => Promise<void>;
}): ReactNode {
	const [filter, setFilter] = useState<FilterState>(INITIAL_FILTER);

	const win = useMemo(() => {
		const filtered = filterProviderModels(catalog, filter.query, filter.kind);
		return windowProviderModels(filtered, filter.offset, 30);
	}, [catalog, filter.query, filter.kind, filter.offset]);

	return (
		<div className="roam-card" data-testid="provider-model-picker">
			<h2>Model Picker</h2>
			<div className="roam-actions">
				<input
					type="search"
					aria-label="Filter models"
					placeholder="Search models by ID, name, or provider..."
					data-testid="provider-model-search"
					value={filter.query}
					onChange={(e) => setFilter((prev) => ({ ...prev, query: e.target.value, offset: 0 }))}
				/>
				<select
					aria-label="Filter by provider"
					data-testid="provider-model-kind-filter"
					value={filter.kind}
					onChange={(e) => setFilter((prev) => ({ ...prev, kind: e.target.value, offset: 0 }))}
				>
					<option value="">All providers</option>
					{kinds.map((k) => (
						<option key={k.kind} value={k.kind}>
							{k.label}
						</option>
					))}
				</select>
				<span data-testid="provider-model-count">
					Showing {win.items.length} of {win.total} models (total loaded: {catalog.length})
				</span>
			</div>

			<div data-testid="provider-model-list">
				{win.items.map((m) => (
					<ModelRow key={m.id} entry={m} selected={selectedModelId === m.id} onSelect={onSelectModel} />
				))}
			</div>
		</div>
	);
}
