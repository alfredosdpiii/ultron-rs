import { readFileSync } from "node:fs";

export type ExportStatus = "frozen" | "deferred";

export type ExportEntry = {
	readonly name: string;
	readonly kind: "value" | "type";
	readonly status: ExportStatus;
	readonly target_pr?: string;
	readonly origin?: string;
};

export type SubpathInventory = {
	readonly subpath: string;
	readonly upstream_source: string;
	readonly upstream_star_reexports?: readonly string[];
	readonly frozen_count: number;
	readonly deferred_count: number;
	readonly exports: readonly ExportEntry[];
};

export type PluginContractSubpathInventory = {
	readonly subpath: string;
	readonly plugin: string;
	readonly upstream_source: string;
	readonly frozen_count: number;
	readonly deferred_count: number;
	readonly exports: readonly ExportEntry[];
};

export type V1ExportInventoryDocument = {
	readonly schema_version: 1;
	readonly oracle_commit: string;
	readonly package_names: readonly string[];
	readonly summary: {
		readonly core_subpaths: number;
		readonly plugin_contract_subpaths: number;
		readonly frozen_exports: number;
		readonly deferred_exports: number;
	};
	readonly subpaths: readonly SubpathInventory[];
	readonly plugin_contract_subpaths: readonly PluginContractSubpathInventory[];
};

export const V1_SUBPATHS = [
	"./v1",
	"./v1/server",
	"./v1/worker",
	"./v1/web",
	"./v1/web/kit",
	"./v1/testing",
	"./v1/testing/component",
	"./v1/testing/register",
] as const;

export type V1Subpath = (typeof V1_SUBPATHS)[number];

const INVENTORY_PATH = new URL("../../schema/v1-export-inventory.json", import.meta.url);
export const V1_EXPORT_INVENTORY: V1ExportInventoryDocument = JSON.parse(
	readFileSync(INVENTORY_PATH, "utf8"),
) as V1ExportInventoryDocument;

export function getSubpathInventory(subpath: string): SubpathInventory | PluginContractSubpathInventory | undefined {
	return (
		V1_EXPORT_INVENTORY.subpaths.find((s) => s.subpath === subpath) ??
		V1_EXPORT_INVENTORY.plugin_contract_subpaths.find((s) => s.subpath === subpath)
	);
}

export function getExportStatus(subpath: string, symbolName: string): ExportEntry | undefined {
	return getSubpathInventory(subpath)?.exports.find((e) => e.name === symbolName);
}

export function isExportFrozen(subpath: string, symbolName: string): boolean {
	return getExportStatus(subpath, symbolName)?.status === "frozen";
}
