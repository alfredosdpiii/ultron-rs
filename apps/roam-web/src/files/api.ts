export type FileScope = {
	readonly machineId: string;
	readonly signInId: string;
	readonly workLeaseId: string;
};

export type FileKind = "directory" | "text" | "markdown" | "image" | "binary" | "unsupported";

export type DirectoryEntry = {
	readonly name: string;
	readonly path: string;
	readonly isDir: boolean;
	readonly size: number;
	readonly modifiedMs: number;
	readonly kind: FileKind;
	readonly mime: string;
};

export type DirectoryWindow = {
	readonly machineId: string;
	readonly dir: string;
	readonly entries: readonly DirectoryEntry[];
	readonly total: number;
	readonly offset: number;
	readonly limit: number;
	readonly hasMore: boolean;
};

export type FilePreview = {
	readonly machineId: string;
	readonly path: string;
	readonly name: string;
	readonly kind: FileKind;
	readonly mime: string;
	readonly totalBytes: number;
	readonly offset: number;
	readonly windowBytes: number;
	readonly truncated: boolean;
	readonly text?: string;
};

export type ConflictPolicy = "fail" | "overwrite" | "rename";

export type UploadProgress = {
	readonly uploadId: string;
	readonly machineId: string;
	readonly targetDir: string;
	readonly filename: string;
	readonly receivedBytes: number;
	readonly totalBytes?: number;
	readonly percent: number;
	readonly state: string;
};

export type UploadFinalizeResult = {
	readonly uploadId: string;
	readonly machineId: string;
	readonly dir: string;
	readonly path: string;
	readonly name: string;
	readonly size: number;
	readonly sha256: string;
	readonly renamed: boolean;
};

export type DirectoryWatchEvent = {
	readonly seq: number;
	readonly machineId: string;
	readonly dir: string;
	readonly path: string;
	readonly name: string;
	readonly kind: string;
	readonly size: number;
	readonly sha256?: string;
	readonly timestampMs: number;
};

export type WatchEventsResponse = {
	readonly machineId: string;
	readonly latestSeq: number;
	readonly events: readonly DirectoryWatchEvent[];
};

function scopeHeaders(scope: FileScope): Record<string, string> {
	return {
		"X-Roam-Machine-Id": scope.machineId,
		"X-Roam-Sign-In": scope.signInId,
		"X-Roam-Work-Lease": scope.workLeaseId,
	};
}

function scopeQuery(scope: FileScope): URLSearchParams {
	return new URLSearchParams({
		machineId: scope.machineId,
		signInId: scope.signInId,
		workLeaseId: scope.workLeaseId,
	});
}

export async function issueLocalGrant(signInId = "web-viewer"): Promise<FileScope> {
	const res = await fetch("/_ultron-roam/files/grants/issue", {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ signInId }),
	});
	if (!res.ok) throw new Error(`grant issue failed: HTTP ${res.status}`);
	return (await res.json()) as FileScope;
}

export async function revokeGrant(workLeaseId: string): Promise<{ readonly revoked: boolean; readonly abortedUploads: number }> {
	const res = await fetch("/_ultron-roam/files/grants/revoke", {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ workLeaseId }),
	});
	if (!res.ok) throw new Error(`grant revoke failed: HTTP ${res.status}`);
	return (await res.json()) as { readonly revoked: boolean; readonly abortedUploads: number };
}

export async function listDirectory(
	scope: FileScope,
	opts: { readonly dir?: string; readonly offset?: number; readonly limit?: number; readonly filter?: string; readonly hidden?: boolean },
): Promise<DirectoryWindow> {
	const qs = new URLSearchParams();
	if (opts.dir) qs.set("dir", opts.dir);
	if (opts.offset !== undefined) qs.set("offset", String(opts.offset));
	if (opts.limit !== undefined) qs.set("limit", String(opts.limit));
	if (opts.filter) qs.set("filter", opts.filter);
	if (opts.hidden) qs.set("hidden", "1");
	const res = await fetch(`/_ultron-roam/files/list?${qs.toString()}`, {
		headers: scopeHeaders(scope),
		cache: "no-store",
	});
	if (!res.ok) throw new Error(`list failed: HTTP ${res.status}`);
	return (await res.json()) as DirectoryWindow;
}

export async function previewFile(scope: FileScope, path: string, offset = 0, limit = 65536): Promise<FilePreview> {
	const qs = new URLSearchParams({ path, offset: String(offset), limit: String(limit) });
	const res = await fetch(`/_ultron-roam/files/preview?${qs.toString()}`, {
		headers: scopeHeaders(scope),
		cache: "no-store",
	});
	if (!res.ok) throw new Error(`preview failed: HTTP ${res.status}`);
	return (await res.json()) as FilePreview;
}

export function buildDownloadUrl(scope: FileScope, path: string): string {
	const qs = scopeQuery(scope);
	qs.set("path", path);
	return `/_ultron-roam/files/download?${qs.toString()}`;
}

export function buildRawUrl(scope: FileScope, path: string): string {
	const qs = scopeQuery(scope);
	qs.set("path", path);
	return `/_ultron-roam/files/raw?${qs.toString()}`;
}

export async function cancelUpload(scope: FileScope, uploadId: string): Promise<void> {
	const qs = new URLSearchParams({ uploadId });
	await fetch(`/_ultron-roam/files/uploads/cancel?${qs.toString()}`, {
		method: "POST",
		headers: scopeHeaders(scope),
	});
}

async function sendUploadChunk(
	scope: FileScope,
	uploadId: string,
	offset: number,
	slice: Uint8Array,
	signal?: AbortSignal,
): Promise<UploadProgress> {
	const qs = new URLSearchParams({ uploadId, offset: String(offset) });
	const res = await fetch(`/_ultron-roam/files/uploads/chunk?${qs.toString()}`, {
		method: "POST",
		headers: { ...scopeHeaders(scope), "Content-Type": "application/octet-stream" },
		body: slice,
		signal,
	});
	if (!res.ok) throw new Error(`upload chunk failed: HTTP ${res.status}`);
	return (await res.json()) as UploadProgress;
}

export async function streamUpload(
	scope: FileScope,
	opts: {
		readonly dir: string;
		readonly filename: string;
		readonly data: Uint8Array;
		readonly conflict: ConflictPolicy;
		readonly chunkSize?: number;
		readonly signal?: AbortSignal;
		readonly onProgress?: (progress: UploadProgress) => void;
		readonly onUploadId?: (uploadId: string) => void;
	},
): Promise<UploadFinalizeResult> {
	const startRes = await fetch("/_ultron-roam/files/uploads/start", {
		method: "POST",
		headers: { ...scopeHeaders(scope), "Content-Type": "application/json" },
		body: JSON.stringify({
			dir: opts.dir,
			filename: opts.filename,
			totalBytes: opts.data.byteLength,
			conflict: opts.conflict,
		}),
		signal: opts.signal,
	});
	if (!startRes.ok) throw new Error(`upload start failed: HTTP ${startRes.status}`);
	const started = (await startRes.json()) as UploadProgress;
	opts.onUploadId?.(started.uploadId);
	opts.onProgress?.(started);

	const step = Math.max(1024, opts.chunkSize ?? 64 * 1024);
	try {
		for (let offset = 0; offset < opts.data.byteLength; offset += step) {
			if (opts.signal?.aborted) throw new Error("upload cancelled");
			const slice = opts.data.slice(offset, Math.min(opts.data.byteLength, offset + step));
			const prog = await sendUploadChunk(scope, started.uploadId, offset, slice, opts.signal);
			opts.onProgress?.(prog);
		}
		const finishQs = new URLSearchParams({ uploadId: started.uploadId });
		const finishRes = await fetch(`/_ultron-roam/files/uploads/finish?${finishQs.toString()}`, {
			method: "POST",
			headers: scopeHeaders(scope),
			signal: opts.signal,
		});
		if (!finishRes.ok) throw new Error(`upload finish failed: HTTP ${finishRes.status}`);
		return (await finishRes.json()) as UploadFinalizeResult;
	} catch (err) {
		await cancelUpload(scope, started.uploadId);
		throw err;
	}
}

export async function pollWatchEvents(
	scope: FileScope,
	opts: { readonly since: number; readonly dir?: string; readonly waitMs?: number; readonly signal?: AbortSignal },
): Promise<WatchEventsResponse> {
	const qs = new URLSearchParams({ since: String(opts.since), waitMs: String(opts.waitMs ?? 2500) });
	if (opts.dir !== undefined) qs.set("dir", opts.dir);
	const res = await fetch(`/_ultron-roam/files/events?${qs.toString()}`, {
		headers: scopeHeaders(scope),
		cache: "no-store",
		signal: opts.signal,
	});
	if (!res.ok) throw new Error(`events failed: HTTP ${res.status}`);
	return (await res.json()) as WatchEventsResponse;
}
