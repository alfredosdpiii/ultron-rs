import { registerHooks } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { ROAM_PACKAGE_NAMES } from "./host-packages.ts";

export const V1_SUBPATH_TARGETS: Readonly<Record<string, string>> = {
	"./v1": "src/v1/index.ts",
	"./v1/server": "src/v1/server.ts",
	"./v1/worker": "src/v1/worker.ts",
	"./v1/web": "src/v1/web.ts",
	"./v1/web/kit": "src/v1/web-kit.ts",
	"./v1/testing": "src/v1/testing.ts",
	"./v1/testing/component": "src/v1/testing-component.ts",
	"./v1/testing/register": "src/v1/testing-register.ts",
};

export class UnsupportedModuleError extends Error {
	readonly code = "unsupported-module" as const;
	readonly specifier: string;

	constructor(specifier: string) {
		super(`unsupported-module: ${specifier} is not a supported Roam v1 subpath`);
		this.name = "UnsupportedModuleError";
		this.specifier = specifier;
	}
}

export function defaultSdkRootDir(): string {
	return path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
}

export function matchRoamPackagePrefix(specifier: string): { readonly pkg: string; readonly subpath: string } | undefined {
	for (const pkg of ROAM_PACKAGE_NAMES) {
		if (specifier === pkg) {
			return { pkg, subpath: "." };
		}
		if (specifier.startsWith(`${pkg}/`)) {
			return { pkg, subpath: `./${specifier.slice(pkg.length + 1)}` };
		}
	}
	return undefined;
}

export function resolveDualNameSpecifier(
	specifier: string,
	sdkRootDir: string = defaultSdkRootDir(),
): string | undefined {
	const matched = matchRoamPackagePrefix(specifier);
	if (!matched) return undefined;
	const rel = V1_SUBPATH_TARGETS[matched.subpath];
	if (!rel) {
		throw new UnsupportedModuleError(specifier);
	}
	return pathToFileURL(path.resolve(sdkRootDir, rel)).href;
}

export function installDualNameResolverHook(sdkRootDir: string = defaultSdkRootDir()): { deregister(): void } {
	return registerHooks({
		resolve(specifier, context, nextResolve) {
			const resolved = resolveDualNameSpecifier(specifier, sdkRootDir);
			if (resolved !== undefined) {
				return { url: resolved, shortCircuit: true };
			}
			return nextResolve(specifier, context);
		},
	});
}
