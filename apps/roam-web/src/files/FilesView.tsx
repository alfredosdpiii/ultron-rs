import { Button } from "@base-ui/react/button";
import { type ChangeEvent, type ReactNode, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import {
	type ConflictPolicy,
	type DirectoryEntry,
	type DirectoryWindow,
	type FilePreview,
	type FileScope,
	type UploadProgress,
	buildDownloadUrl,
	buildRawUrl,
	cancelUpload,
	issueLocalGrant,
	listDirectory,
	pollWatchEvents,
	previewFile,
	streamUpload,
} from "./api.ts";

const PAGE_LIMIT = 100;

export function formatFileSize(bytes: number): string {
	if (bytes < 1024) return `${bytes} B`;
	if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
	return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

type ListQueryState = {
	readonly dir: string;
	readonly offset: number;
	readonly filter: string;
	readonly hidden: boolean;
};

async function fetchMarkedWindow(scope: FileScope, query: ListQueryState): Promise<DirectoryWindow> {
	performance.mark("roam-files-list-start");
	const win = await listDirectory(scope, {
		dir: query.dir,
		offset: query.offset,
		limit: PAGE_LIMIT,
		filter: query.filter,
		hidden: query.hidden,
	});
	performance.mark("roam-files-list-end");
	performance.measure("roam-files-list-100", "roam-files-list-start", "roam-files-list-end");
	return win;
}

type FilesListPaneProps = {
	readonly listing: DirectoryWindow | null;
	readonly offset: number;
	readonly onSelect: (entry: DirectoryEntry) => void;
	readonly onPage: (nextOffset: number) => void;
};

function FilesListPane(props: FilesListPaneProps): ReactNode {
	const listing = props.listing;
	return (
		<div className="roam-files-list-pane" data-testid="files-list-pane">
			<div className="roam-files-meta" data-testid="files-total-count">
				{listing ? `${listing.entries.length} of ${listing.total} items` : "Loading..."}
			</div>
			{listing !== null && listing.entries.length === 0 ? (
				<p className="roam-files-empty" data-testid="files-empty">
					Empty folder
				</p>
			) : null}
			<ul className="roam-files-list" data-testid="files-list">
				{listing?.entries.map((entry) => (
					<li key={entry.path} className="roam-files-row" data-testid="files-row" data-file-name={entry.name}>
						<button type="button" className="roam-files-row-btn" onClick={() => props.onSelect(entry)}>
							<span className="roam-files-row-name">{entry.isDir ? `${entry.name}/` : entry.name}</span>
							<span className="roam-files-row-meta">
								{entry.kind} · {entry.isDir ? "dir" : formatFileSize(entry.size)}
							</span>
						</button>
					</li>
				))}
			</ul>
			{listing !== null && listing.total > PAGE_LIMIT ? (
				<div className="roam-actions">
					<Button
						className="roam-btn"
						data-testid="files-prev-btn"
						disabled={props.offset === 0}
						onClick={() => props.onPage(Math.max(0, props.offset - PAGE_LIMIT))}
					>
						Prev
					</Button>
					<Button
						className="roam-btn"
						data-testid="files-next-btn"
						disabled={!listing.hasMore}
						onClick={() => props.onPage(props.offset + PAGE_LIMIT)}
					>
						Next
					</Button>
				</div>
			) : null}
		</div>
	);
}

type FilesPreviewPaneProps = {
	readonly scope: FileScope | null;
	readonly selected: FilePreview | null;
};

function FilesPreviewPane(props: FilesPreviewPaneProps): ReactNode {
	if (!props.selected || !props.scope) {
		return (
			<div className="roam-files-preview-pane" data-testid="files-preview">
				<p className="roam-files-empty">Select a file to preview or download.</p>
			</div>
		);
	}
	const item = props.selected;
	return (
		<div className="roam-files-preview-pane" data-testid="files-preview">
			<div className="roam-files-preview-head">
				<strong data-testid="files-preview-name">{item.name}</strong>
				<span data-testid="files-preview-kind">
					{item.kind} · {formatFileSize(item.totalBytes)}
					{item.truncated ? " (windowed)" : ""}
				</span>
				<a
					className="roam-btn roam-btn-primary"
					data-testid="files-download-link"
					href={buildDownloadUrl(props.scope, item.path)}
					download={item.name}
				>
					Download
				</a>
			</div>
			{item.kind === "image" ? (
				<img
					className="roam-files-preview-img"
					data-testid="files-preview-img"
					src={buildRawUrl(props.scope, item.path)}
					alt={item.name}
				/>
			) : item.text !== undefined ? (
				<pre className="roam-files-preview-text" data-testid="files-preview-text">
					{item.text}
				</pre>
			) : (
				<p className="roam-files-empty" data-testid="files-preview-unsupported">
					Binary or unsupported preview ({item.mime}). Use Download to retrieve safely.
				</p>
			)}
		</div>
	);
}

function startWatchLoop(
	scope: FileScope,
	getQuery: () => ListQueryState,
	onChanged: () => void,
	signal: AbortSignal,
): void {
	let seq = 0;
	const run = async () => {
		while (!signal.aborted) {
			try {
				const resp = await pollWatchEvents(scope, { since: seq, dir: getQuery().dir, waitMs: 2500, signal });
				if (resp.latestSeq > seq) seq = resp.latestSeq;
				if (resp.events.length > 0 && !signal.aborted) onChanged();
			} catch {
				if (signal.aborted) return;
				await new Promise<void>((resolve) => {
					setTimeout(resolve, 400);
				});
			}
		}
	};
	void run();
}

function initialDirFromLocation(): string {
	return new URLSearchParams(globalThis.location?.search ?? "").get("dir") ?? "";
}

export function FilesView(): ReactNode {
	const [scope, setScope] = useState<FileScope | null>(null);
	const [query, setQuery] = useState<ListQueryState>(() => ({
		dir: initialDirFromLocation(),
		offset: 0,
		filter: "",
		hidden: false,
	}));
	const [listing, setListing] = useState<DirectoryWindow | null>(null);
	const [selected, setSelected] = useState<FilePreview | null>(null);
	const [status, setStatus] = useState<{ readonly error: string | null; readonly notice: string | null }>({
		error: null,
		notice: null,
	});
	const [conflict, setConflict] = useState<ConflictPolicy>("fail");
	const [uploadProg, setUploadProg] = useState<UploadProgress | null>(null);
	const queryRef = useRef(query);
	const scopeRef = useRef<FileScope | null>(null);
	const uploadCtrlRef = useRef<{ abort: AbortController | null; uploadId: string | null }>({
		abort: null,
		uploadId: null,
	});

	const loadList = (activeScope: FileScope, nextQuery: ListQueryState) => {
		queryRef.current = nextQuery;
		setQuery(nextQuery);
		void fetchMarkedWindow(activeScope, nextQuery)
			.then((win) => {
				setListing(win);
				setStatus((prev) => ({ ...prev, error: null }));
			})
			.catch((err: unknown) => {
				setStatus((prev) => ({ ...prev, error: err instanceof Error ? err.message : String(err) }));
			});
	};

	useMountEffect(() => {
		focusRouteHeading();
		const watchAbort = new AbortController();
		void issueLocalGrant()
			.then((issued) => {
				if (watchAbort.signal.aborted) return;
				scopeRef.current = issued;
				setScope(issued);
				(globalThis as Record<string, unknown>).__ROAM_FILE_SCOPE__ = issued;
				loadList(issued, queryRef.current);
				startWatchLoop(issued, () => queryRef.current, () => loadList(issued, queryRef.current), watchAbort.signal);
			})
			.catch((err: unknown) => {
				if (!watchAbort.signal.aborted) {
					setStatus({ error: err instanceof Error ? err.message : String(err), notice: null });
				}
			});
		return () => watchAbort.abort();
	});

	const updateQuery = (patch: Partial<ListQueryState>) => {
		const next = { ...queryRef.current, ...patch };
		if (scopeRef.current) loadList(scopeRef.current, next);
		else setQuery(next);
	};

	const handleSelect = (entry: DirectoryEntry) => {
		const activeScope = scopeRef.current;
		if (!activeScope) return;
		if (entry.isDir) {
			setSelected(null);
			loadList(activeScope, { ...queryRef.current, dir: entry.path, offset: 0 });
			return;
		}
		void previewFile(activeScope, entry.path)
			.then((prev) => setSelected(prev))
			.catch((err: unknown) => {
				setStatus((s) => ({ ...s, error: err instanceof Error ? err.message : String(err) }));
			});
	};

	const handleFileChange = async (ev: ChangeEvent<HTMLInputElement>) => {
		const file = ev.target.files?.[0];
		ev.target.value = "";
		const activeScope = scopeRef.current;
		if (!file || !activeScope) return;
		const controller = new AbortController();
		uploadCtrlRef.current = { abort: controller, uploadId: null };
		setStatus({ error: null, notice: null });
		try {
			const bytes = new Uint8Array(await file.arrayBuffer());
			const done = await streamUpload(activeScope, {
				dir: queryRef.current.dir,
				filename: file.name,
				data: bytes,
				conflict,
				chunkSize: 16 * 1024,
				signal: controller.signal,
				onUploadId: (id) => {
					uploadCtrlRef.current.uploadId = id;
				},
				onProgress: setUploadProg,
			});
			setUploadProg(null);
			setStatus({ error: null, notice: `Uploaded ${done.name} (${formatFileSize(done.size)})` });
			loadList(activeScope, queryRef.current);
		} catch (err: unknown) {
			setUploadProg(null);
			setStatus({ error: err instanceof Error ? err.message : String(err), notice: null });
		}
	};

	const handleCancelUpload = () => {
		uploadCtrlRef.current.abort?.abort();
		if (scopeRef.current && uploadCtrlRef.current.uploadId) {
			void cancelUpload(scopeRef.current, uploadCtrlRef.current.uploadId);
		}
		setUploadProg(null);
		setStatus({ error: null, notice: "Upload cancelled" });
	};

	const parentDir = query.dir.includes("/") ? query.dir.slice(0, query.dir.lastIndexOf("/")) : "";

	return (
		<section className="roam-card roam-files-root" data-testid="files-view">
			<div className="roam-files-toolbar">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					Files
				</h1>
				<span className="roam-files-meta" data-testid="files-machine-id">
					{scope ? scope.machineId : "connecting"}
				</span>
				<span className="roam-files-meta" data-testid="files-dir-path">
					/{query.dir}
				</span>
				{query.dir ? (
					<Button
						className="roam-btn"
						data-testid="files-up-btn"
						onClick={() => {
							setSelected(null);
							updateQuery({ dir: parentDir, offset: 0 });
						}}
					>
						Up
					</Button>
				) : null}
			</div>

			<div className="roam-files-controls">
				<input
					type="search"
					className="roam-files-input"
					data-testid="files-filter-input"
					placeholder="Filter files..."
					value={query.filter}
					onChange={(e) => updateQuery({ filter: e.target.value, offset: 0 })}
				/>
				<label className="roam-files-checkbox">
					<input
						type="checkbox"
						data-testid="files-hidden-toggle"
						checked={query.hidden}
						onChange={(e) => updateQuery({ hidden: e.target.checked, offset: 0 })}
					/>
					Hidden
				</label>
				<select
					className="roam-files-select"
					data-testid="files-conflict-select"
					aria-label="Upload conflict policy"
					value={conflict}
					onChange={(e) => setConflict(e.target.value as ConflictPolicy)}
				>
					<option value="fail">Conflict: fail</option>
					<option value="rename">Conflict: rename</option>
					<option value="overwrite">Conflict: overwrite</option>
				</select>
				<label className="roam-btn roam-btn-primary">
					Upload
					<input
						type="file"
						className="roam-files-hidden-input"
						data-testid="files-upload-input"
						onChange={(e) => void handleFileChange(e)}
					/>
				</label>
			</div>

			{uploadProg ? (
				<div className="roam-banner" data-testid="files-upload-progress">
					<span>
						Uploading {uploadProg.filename}: {uploadProg.percent}% ({formatFileSize(uploadProg.receivedBytes)})
					</span>
					<Button className="roam-btn" data-testid="files-upload-cancel" onClick={handleCancelUpload}>
						Cancel
					</Button>
				</div>
			) : null}
			{status.notice ? (
				<div className="roam-banner" role="status" data-testid="files-upload-notice">
					{status.notice}
				</div>
			) : null}
			{status.error ? (
				<div className="roam-error-card" role="alert" data-testid="files-error">
					{status.error}
				</div>
			) : null}

			<div className="roam-files-layout">
				<FilesListPane
					listing={listing}
					offset={query.offset}
					onSelect={handleSelect}
					onPage={(nextOffset) => updateQuery({ offset: nextOffset })}
				/>
				<FilesPreviewPane scope={scope} selected={selected} />
			</div>
		</section>
	);
}
