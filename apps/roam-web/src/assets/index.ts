import * as BaseUiButton from "@base-ui/react/button";
import * as BaseUiCollapsible from "@base-ui/react/collapsible";
import * as BaseUiPopover from "@base-ui/react/popover";
import * as BaseUiTooltip from "@base-ui/react/tooltip";
import * as v1 from "@ultron/roam/v1";
import * as v1web from "@ultron/roam/v1/web";
import * as v1webKit from "@ultron/roam/v1/web/kit";
import { type HostPackageId, WEB_HOST_PACKAGE_IDS } from "@ultron/roam/v1/web";
import * as Marked from "marked";
import * as React from "react";
import * as jsx from "react/jsx-runtime";
import * as ReactDom from "react-dom";
import * as ReactDomClient from "react-dom/client";

export const WEB_MODULES = {
	"@ultron/roam/v1": v1,
	"@ultron/roam/v1/web": v1web,
	"@ultron/roam/v1/web/kit": v1webKit,
	"@earendil-works/pi-roam/v1": v1,
	"@earendil-works/pi-roam/v1/web": v1web,
	"@earendil-works/pi-roam/v1/web/kit": v1webKit,
	react: React,
	"react/jsx-runtime": jsx,
	"react-dom": ReactDom,
	"react-dom/client": ReactDomClient,
	"@base-ui/react/button": BaseUiButton,
	"@base-ui/react/collapsible": BaseUiCollapsible,
	"@base-ui/react/popover": BaseUiPopover,
	"@base-ui/react/tooltip": BaseUiTooltip,
	marked: Marked,
} satisfies Record<HostPackageId, object>;

const ALLOWED_SET = new Set<string>(WEB_HOST_PACKAGE_IDS);
const SDK_WEB_PACKAGE_ID: HostPackageId = "@ultron/roam/v1/web";

export class DisallowedHostImportError extends Error {
	readonly specifier: string;
	readonly allowed: readonly HostPackageId[];

	constructor(specifier: string) {
		super(`Disallowed bare host import "${specifier}". Allowed host packages: ${WEB_HOST_PACKAGE_IDS.join(", ")}`);
		this.name = "DisallowedHostImportError";
		this.specifier = specifier;
		this.allowed = WEB_HOST_PACKAGE_IDS;
	}
}

export function resolveHostModule(specifier: string): object {
	if (!ALLOWED_SET.has(specifier)) {
		throw new DisallowedHostImportError(specifier);
	}
	return WEB_MODULES[specifier as HostPackageId];
}

export type PeerIdentityReport = {
	readonly singletonOk: boolean;
	readonly reactMatch: boolean;
	readonly reactDomMatch: boolean;
	readonly sdkWebMatch: boolean;
	readonly hostPackageCount: number;
};

export function verifySingletonPeers(
	facetReact: unknown = React,
	facetReactDom: unknown = ReactDom,
	facetSdkWeb: unknown = v1web,
): PeerIdentityReport {
	const reactMatch = facetReact === WEB_MODULES.react;
	const reactDomMatch = facetReactDom === WEB_MODULES["react-dom"];
	const sdkWebMatch = facetSdkWeb === WEB_MODULES[SDK_WEB_PACKAGE_ID];
	return {
		singletonOk: reactMatch && reactDomMatch && sdkWebMatch,
		reactMatch,
		reactDomMatch,
		sdkWebMatch,
		hostPackageCount: WEB_HOST_PACKAGE_IDS.length,
	};
}

export type CssHeadTarget = {
	readonly appendChild: (node: HTMLElement) => unknown;
	readonly removeChild: (node: HTMLElement) => unknown;
};

export type CssNodeHandle = {
	readonly hash: string;
	readonly href: string;
	readonly generation: number;
	readonly dispose: () => void;
};

export type CssRegistry = {
	readonly loadFacetCss: (hash: string, href: string, generation: number) => CssNodeHandle;
	readonly disposeGenerationCss: (generation: number) => number;
	readonly activeCount: () => number;
	readonly activeHashes: () => readonly string[];
};

function createStylesheetNode(hash: string, href: string, generation: number, targetHead?: CssHeadTarget): HTMLElement | undefined {
	if (typeof document === "undefined" || !document.createElement) return undefined;
	const link = document.createElement("link");
	link.rel = "stylesheet";
	link.href = href;
	link.dataset.roamCssHash = hash;
	link.dataset.roamGeneration = String(generation);
	if (targetHead) targetHead.appendChild(link);
	else document.head?.appendChild(link);
	return link;
}

function detachStylesheetNode(node: HTMLElement | undefined, targetHead?: CssHeadTarget): void {
	if (!node) return;
	if (targetHead) {
		targetHead.removeChild(node);
		return;
	}
	node.remove?.();
}

export function createCssRegistry(targetHead?: CssHeadTarget): CssRegistry {
	const entries = new Map<string, { generation: number; href: string; node?: HTMLElement; refs: number }>();

	const releaseHash = (hash: string): void => {
		const entry = entries.get(hash);
		if (!entry) return;
		entry.refs -= 1;
		if (entry.refs <= 0) {
			detachStylesheetNode(entry.node, targetHead);
			entries.delete(hash);
		}
	};

	const loadFacetCss = (hash: string, href: string, generation: number): CssNodeHandle => {
		const existing = entries.get(hash);
		if (existing) {
			existing.refs += 1;
			existing.generation = generation;
		} else {
			const node = createStylesheetNode(hash, href, generation, targetHead);
			entries.set(hash, { generation, href, node, refs: 1 });
		}
		let disposed = false;
		return {
			hash,
			href,
			generation,
			dispose: () => {
				if (disposed) return;
				disposed = true;
				releaseHash(hash);
			},
		};
	};

	const disposeGenerationCss = (generation: number): number => {
		let removed = 0;
		for (const [hash, entry] of entries.entries()) {
			if (entry.generation <= generation) {
				detachStylesheetNode(entry.node, targetHead);
				entries.delete(hash);
				removed += 1;
			}
		}
		return removed;
	};

	return {
		loadFacetCss,
		disposeGenerationCss,
		activeCount: () => entries.size,
		activeHashes: () => [...entries.keys()],
	};
}
