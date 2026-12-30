export const RELEASE_PINNED_ROAM_VERSION = "1.0.2" as const;

export interface ScaffoldOptions {
	readonly name: string;
	readonly title?: string;
	readonly description?: string;
	readonly roamVersion?: string;
}

export function scaffoldThirdPartyPluginFiles(opts: ScaffoldOptions): Readonly<Record<string, string>> {
	const title = opts.title ?? opts.name;
	const description = opts.description ?? `Third-party v1 Roam plugin (${opts.name})`;
	const roamVersion = opts.roamVersion ?? RELEASE_PINNED_ROAM_VERSION;

	const pluginJson = JSON.stringify(
		{
			name: opts.name,
			version: "0.1.0",
			title,
			description,
			icon: null,
			requires: [],
			default: "on",
			facets: ["server", "worker", "web"],
		},
		null,
		2,
	);

	const packageJson = JSON.stringify(
		{
			name: opts.name.replace(".", "-"),
			version: "0.1.0",
			private: true,
			type: "module",
			exports: {
				".": "./plugin.mjs",
				"./server": "./server.mjs",
				"./worker": "./worker.mjs",
				"./web": "./web.mjs",
			},
			peerDependencies: {
				"@earendil-works/pi-roam": `=${roamVersion}`,
				react: "=19.1.0",
				"react-dom": "=19.1.0",
			},
			dependencies: {},
		},
		null,
		2,
	);

	const pluginMjs = [
		'import { SUBPATH } from "@earendil-works/pi-roam/v1";',
		'import { registerServer } from "./server.mjs";',
		'import { registerWorker } from "./worker.mjs";',
		"",
		"export const sdkSubpath = SUBPATH;",
		"",
		"export function register(api) {",
		"\tregisterServer(api);",
		"\tregisterWorker(api);",
		"}",
		"",
	].join("\n");

	const serverMjs = [
		'import { SUBPATH } from "@earendil-works/pi-roam/v1/server";',
		"",
		"export const serverSubpath = SUBPATH;",
		"",
		"export function registerServer(api) {",
		'\tapi.registerAction("increment", async (payload, ctx) => {',
		'\t\tconst delta = typeof payload?.delta === "number" ? payload.delta : 1;',
		'\t\tconst prev = Number((await ctx.read("count")) ?? 0);',
		"\t\tconst next = prev + delta;",
		'\t\tawait ctx.call("set", { key: "count", value: next });',
		'\t\tconst summary = await ctx.invokeOffer("summarize", { count: next });',
		"\t\treturn { count: next, summary };",
		"\t});",
		"}",
		"",
	].join("\n");

	const workerMjs = [
		'import { SUBPATH } from "@earendil-works/pi-roam/v1/worker";',
		"",
		"export const workerSubpath = SUBPATH;",
		"",
		"export function registerWorker(api) {",
		'\tapi.registerOffer("summarize", async (payload) => {',
		'\t\tconst count = typeof payload?.count === "number" ? payload.count : 0;',
		'\t\treturn { label: "count=" + String(count), count };',
		"\t});",
		"}",
		"",
	].join("\n");

	const webMjs = [
		'import { SUBPATH } from "@earendil-works/pi-roam/v1/web";',
		"",
		"export const webSubpath = SUBPATH;",
		"",
		"export function renderView(state, revision) {",
		"\tconst count = Number(state.count ?? 0);",
		`\treturn '<section data-plugin="${opts.name}" data-revision="' + String(revision) + '"><h1>${title}</h1><p data-testid="count">' + String(count) + '</p></section>';`,
		"}",
		"",
	].join("\n");

	return {
		"plugin.json": `${pluginJson}\n`,
		"package.json": `${packageJson}\n`,
		"plugin.mjs": pluginMjs,
		"server.mjs": serverMjs,
		"worker.mjs": workerMjs,
		"web.mjs": webMjs,
	};
}
