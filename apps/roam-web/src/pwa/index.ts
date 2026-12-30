export type PwaStatus = {
	readonly supported: boolean;
	readonly registered: boolean;
	readonly scope: string | null;
	readonly updateAvailable: boolean;
	readonly offline: boolean;
	readonly manifestOk: boolean;
	readonly lastError?: string;
};

export type ServiceWorkerContainerLike = {
	readonly register: (
		scriptUrl: string,
		options?: { readonly scope?: string },
	) => Promise<{
		readonly scope: string;
		readonly waiting?: unknown;
		readonly addEventListener?: (type: "updatefound", cb: () => void) => void;
	}>;
};

export type PwaOptions = {
	readonly serviceWorker?: ServiceWorkerContainerLike;
	readonly fetchImpl?: typeof fetch;
	readonly isOnline?: () => boolean;
	readonly onChange?: (status: PwaStatus) => void;
};

export async function checkManifestHealth(
	fetchImpl: typeof fetch = globalThis.fetch,
): Promise<{ readonly ok: boolean; readonly error?: string }> {
	if (!fetchImpl) return { ok: false, error: "fetch unavailable" };
	try {
		const res = await fetchImpl("/manifest.webmanifest?v=3", { cache: "no-cache" });
		if (!res.ok) return { ok: false, error: `manifest HTTP ${res.status}` };
		const doc = (await res.json()) as { name?: unknown; short_name?: unknown };
		const valid = typeof doc.name === "string" || typeof doc.short_name === "string";
		return valid ? { ok: true } : { ok: false, error: "manifest missing name" };
	} catch (err) {
		return { ok: false, error: err instanceof Error ? err.message : String(err) };
	}
}

export async function registerPwaShell(options: PwaOptions = {}): Promise<PwaStatus> {
	const sw = options.serviceWorker ?? (globalThis.navigator?.serviceWorker as ServiceWorkerContainerLike | undefined);
	const offline = options.isOnline ? !options.isOnline() : globalThis.navigator?.onLine === false;
	const manifest = await checkManifestHealth(options.fetchImpl);

	const initial: PwaStatus = {
		supported: Boolean(sw),
		registered: false,
		scope: null,
		updateAvailable: false,
		offline,
		manifestOk: manifest.ok,
		lastError: manifest.error,
	};
	if (!sw) {
		options.onChange?.(initial);
		return initial;
	}

	try {
		const reg = await sw.register("/sw.js", { scope: "/" });
		let status: PwaStatus = {
			...initial,
			registered: true,
			scope: reg.scope,
			updateAvailable: Boolean(reg.waiting),
		};
		reg.addEventListener?.("updatefound", () => {
			status = { ...status, updateAvailable: true };
			options.onChange?.(status);
		});
		options.onChange?.(status);
		return status;
	} catch (err) {
		const failed: PwaStatus = {
			...initial,
			lastError: err instanceof Error ? err.message : String(err),
		};
		options.onChange?.(failed);
		return failed;
	}
}
