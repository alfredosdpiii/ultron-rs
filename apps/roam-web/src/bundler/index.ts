export const HOST_WEB_PEERS = [
	"react",
	"react-dom",
	"react-dom/client",
	"react/jsx-runtime",
	"react/jsx-dev-runtime",
	"@ultron/roam/v1",
	"@ultron/roam/v1/web",
	"@ultron/roam/v1/web/kit",
	"@earendil-works/pi-roam/v1",
	"@earendil-works/pi-roam/v1/web",
	"@earendil-works/pi-roam/v1/web/kit",
	"@base-ui/react",
	"marked",
] as const;

const EXTERNAL_EXACT: ReadonlySet<string> = new Set(HOST_WEB_PEERS);
const EXTERNAL_PREFIXES = ["react/", "react-dom/", "@base-ui/react/", "@earendil-works/elanor-"] as const;
const ROAM_PREFIXES = ["@ultron/roam", "@earendil-works/pi-roam"] as const;
const ALLOWED_ROAM_WEB_SUBPATHS: ReadonlySet<string> = new Set([
	"/v1",
	"/v1/web",
	"/v1/web/kit",
]);

export class WebBundlerError extends Error {
	readonly code: "unsupported-module" | "missing-local-module";
	readonly specifier: string;

	constructor(code: "unsupported-module" | "missing-local-module", specifier: string, message: string) {
		super(`${code}: ${message}`);
		this.name = "WebBundlerError";
		this.code = code;
		this.specifier = specifier;
	}
}

export function isExternalHostPeer(specifier: string): boolean {
	if (EXTERNAL_EXACT.has(specifier)) return true;
	return EXTERNAL_PREFIXES.some((prefix) => specifier.startsWith(prefix));
}

function validateRoamImportSpecifier(specifier: string): void {
	for (const pkg of ROAM_PREFIXES) {
		if (specifier === pkg) {
			throw new WebBundlerError("unsupported-module", specifier, `root specifier "${specifier}" is not a v1 web peer`);
		}
		if (specifier.startsWith(`${pkg}/`)) {
			const sub = specifier.slice(pkg.length);
			if (!ALLOWED_ROAM_WEB_SUBPATHS.has(sub)) {
				throw new WebBundlerError("unsupported-module", specifier, `unsupported Roam web peer "${specifier}"`);
			}
		}
	}
}

export function createImportMapEntries(basePrefix = "/_pi-roam/peers"): Readonly<Record<string, string>> {
	const prefix = basePrefix.endsWith("/") ? basePrefix.slice(0, -1) : basePrefix;
	return {
		react: `${prefix}/react.js`,
		"react-dom": `${prefix}/react-dom.js`,
		"react-dom/client": `${prefix}/react-dom-client.js`,
		"react/jsx-runtime": `${prefix}/react-jsx-runtime.js`,
		"@base-ui/react": `${prefix}/base-ui-react.js`,
		marked: `${prefix}/marked.js`,
		"@ultron/roam/v1": `${prefix}/roam-v1.js`,
		"@ultron/roam/v1/web": `${prefix}/roam-v1-web.js`,
		"@ultron/roam/v1/web/kit": `${prefix}/roam-v1-web-kit.js`,
		"@earendil-works/pi-roam/v1": `${prefix}/roam-v1.js`,
		"@earendil-works/pi-roam/v1/web": `${prefix}/roam-v1-web.js`,
		"@earendil-works/pi-roam/v1/web/kit": `${prefix}/roam-v1-web-kit.js`,
	};
}

export interface WebBundleInput {
	readonly pluginId: string;
	readonly entryCode: string;
	readonly localModules?: Readonly<Record<string, string>>;
}

export interface WebBundleOutput {
	readonly pluginId: string;
	readonly code: string;
	readonly externalPeers: readonly string[];
	readonly contentHash: string;
}

const IMPORT_RE = /(^\s*import\s+(?:[\s\S]*?\s+from\s+)?["'])([^"']+)(["']\s*;?)/gm;

function fnv1aHex(text: string): string {
	let hash = 0x811c9dc5;
	for (let i = 0; i < text.length; i++) {
		hash ^= text.charCodeAt(i);
		hash = Math.imul(hash, 0x01000193) >>> 0;
	}
	return hash.toString(16).padStart(8, "0");
}

function inlineRelativeImports(
	code: string,
	localModules: Readonly<Record<string, string>>,
	externalPeers: Set<string>,
	visited: Set<string>,
): string {
	const inlinedChunks: string[] = [];
	const rewritten = code.replace(IMPORT_RE, (full, _prefix: string, specifier: string) => {
		validateRoamImportSpecifier(specifier);
		if (isExternalHostPeer(specifier)) {
			externalPeers.add(specifier);
			return full;
		}
		if (specifier.startsWith("./") || specifier.startsWith("../")) {
			const modSource = localModules[specifier];
			if (modSource === undefined) {
				throw new WebBundlerError("missing-local-module", specifier, `local module "${specifier}" not found`);
			}
			if (!visited.has(specifier)) {
				visited.add(specifier);
				const nested = inlineRelativeImports(modSource, localModules, externalPeers, visited);
				inlinedChunks.push(nested.replace(/^\s*export\s+/gm, ""));
			}
			return "";
		}
		externalPeers.add(specifier);
		return full;
	});
	return [...inlinedChunks, rewritten].filter((part) => part.trim().length > 0).join("\n");
}

export function bundleThirdPartyWebFacet(input: WebBundleInput): WebBundleOutput {
	const externalPeers = new Set<string>();
	const code = inlineRelativeImports(input.entryCode, input.localModules ?? {}, externalPeers, new Set());
	const peersSorted = Array.from(externalPeers).sort();
	return {
		pluginId: input.pluginId,
		code,
		externalPeers: peersSorted,
		contentHash: fnv1aHex(code),
	};
}
