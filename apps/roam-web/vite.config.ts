import path from "node:path";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const ROOT_DIR = path.dirname(fileURLToPath(import.meta.url));
const SDK_V1 = path.resolve(ROOT_DIR, "../../packages/roam-sdk/src/v1");
const SDK_HOST = path.resolve(ROOT_DIR, "../../packages/roam-sdk/src/host");
const SDK_CATALOG = path.resolve(ROOT_DIR, "../../packages/roam-sdk/src/catalog");

function nodeBuiltinsBrowserPlugin(): Plugin {
	const FS_ID = "\0roam-browser-fs";
	const ZLIB_ID = "\0roam-browser-zlib";
	return {
		name: "roam-node-builtins-browser",
		enforce: "pre",
		resolveId(source) {
			if (source === "node:fs") return FS_ID;
			if (source === "node:zlib") return ZLIB_ID;
			return null;
		},
		load(id) {
			if (id === FS_ID) {
				return `export function readFileSync() { return JSON.stringify({ schema_version: 1, oracle_commit: "d5c6ac06", package_names: ["@ultron/roam", "@earendil-works/pi-roam"], summary: { core_subpaths: 8, plugin_contract_subpaths: 0, frozen_exports: 0, deferred_exports: 0 }, subpaths: [], plugin_contract_subpaths: [] }); }`;
			}
			if (id === ZLIB_ID) {
				return `export function deflateRawSync(b) { return b; }\nexport function inflateRawSync(b) { return b; }`;
			}
			return null;
		},
	};
}

export default defineConfig({
	plugins: [nodeBuiltinsBrowserPlugin(), react()],
	resolve: {
		dedupe: ["react", "react-dom", "@base-ui/react"],
		alias: [
			{ find: /^@ultron\/roam\/v1\/web\/kit$/, replacement: path.join(SDK_V1, "web-kit.ts") },
			{ find: /^@ultron\/roam\/v1\/web$/, replacement: path.join(SDK_V1, "web.ts") },
			{ find: /^@ultron\/roam\/v1$/, replacement: path.join(SDK_V1, "index.ts") },
			{ find: /^@ultron\/roam\/host$/, replacement: path.join(SDK_HOST, "index.ts") },
			{ find: /^@ultron\/roam\/catalog$/, replacement: path.join(SDK_CATALOG, "index.ts") },
			{ find: /^@earendil-works\/pi-roam\/v1\/web\/kit$/, replacement: path.join(SDK_V1, "web-kit.ts") },
			{ find: /^@earendil-works\/pi-roam\/v1\/web$/, replacement: path.join(SDK_V1, "web.ts") },
			{ find: /^@earendil-works\/pi-roam\/v1$/, replacement: path.join(SDK_V1, "index.ts") },
		],
	},
	build: {
		outDir: "dist",
		emptyOutDir: true,
		manifest: true,
		target: "es2022",
		sourcemap: false,
		rollupOptions: {
			output: {
				entryFileNames: "assets/[name]-[hash].js",
				chunkFileNames: "assets/[name]-[hash].js",
				assetFileNames: "assets/[name]-[hash][extname]",
			},
		},
	},
});
