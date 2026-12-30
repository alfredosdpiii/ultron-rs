export const ROAM_PACKAGE_NAMES = ["@earendil-works/pi-roam", "@ultron/roam"] as const;

export const HOST_PACKAGES: ReadonlySet<string> = new Set([
	"@earendil-works/pi-roam",
	"@ultron/roam",
	"react",
	"react-dom",
	"@base-ui/react",
	"marked",
]);

const HOST_PACKAGE_PREFIXES = ["@earendil-works/elanor-"] as const;
const INSTALLED_FIELDS = ["dependencies", "optionalDependencies"] as const;

export function basePackageName(specifier: string): string {
	if (specifier.startsWith("@")) {
		const parts = specifier.split("/");
		return parts.length >= 2 ? `${parts[0]}/${parts[1]}` : specifier;
	}
	return specifier.split("/")[0] ?? specifier;
}

export function isHostPackage(name: string, hosts: ReadonlySet<string> = HOST_PACKAGES): boolean {
	const pkg = basePackageName(name);
	if (hosts.has(pkg)) return true;
	return HOST_PACKAGE_PREFIXES.some((prefix) => pkg.startsWith(prefix));
}

export type HostDependencyViolation = {
	readonly field: (typeof INSTALLED_FIELDS)[number];
	readonly name: string;
};

export function hostDependencyIn(
	fields: Readonly<Record<string, unknown>>,
	hosts: ReadonlySet<string> = HOST_PACKAGES,
): HostDependencyViolation | undefined {
	for (const field of INSTALLED_FIELDS) {
		const deps = fields[field];
		if (typeof deps !== "object" || deps === null || Array.isArray(deps)) continue;
		for (const name of Object.keys(deps as Record<string, unknown>)) {
			if (isHostPackage(name, hosts)) {
				return { field, name };
			}
		}
	}
	return undefined;
}
