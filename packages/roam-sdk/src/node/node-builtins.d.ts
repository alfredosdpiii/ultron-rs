declare module "node:module" {
	export interface ResolveContext {
		readonly conditions?: readonly string[];
		readonly parentURL?: string;
	}
	export interface ResolveResult {
		readonly url: string;
		readonly shortCircuit?: boolean;
	}
	export type NextResolve = (specifier: string, context?: ResolveContext) => ResolveResult;
	export interface ModuleHooks {
		resolve?: (specifier: string, context: ResolveContext, nextResolve: NextResolve) => ResolveResult;
	}
	export function registerHooks(hooks: ModuleHooks): { deregister(): void };
}

declare module "node:path" {
	const pathMod: {
		dirname(p: string): string;
		resolve(...paths: string[]): string;
	};
	export default pathMod;
}

declare module "node:url" {
	export function fileURLToPath(url: string | URL): string;
	export function pathToFileURL(path: string): URL;
}
