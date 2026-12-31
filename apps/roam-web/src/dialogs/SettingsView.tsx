import { Button } from "@base-ui/react/button";
import { type ReactNode, useMemo, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import {
	type ObjectSummary,
	type ThingsSnapshot,
	apiRequest,
} from "../frame/model.ts";
import {
	canConfirmArchive,
	checkProtectedControl,
	computeSettingsWindow,
	createFocusRestorer,
	reorderIds,
	validateSiblingName,
	wouldCreateMoveCycle,
} from "./model.ts";

type ActiveDialog =
	| { readonly kind: "none" }
	| { readonly kind: "add"; readonly openAccessVersion: number }
	| { readonly kind: "manage"; readonly obj: ObjectSummary; readonly openAccessVersion: number }
	| { readonly kind: "move"; readonly obj: ObjectSummary; readonly openAccessVersion: number }
	| { readonly kind: "archive"; readonly obj: ObjectSummary; readonly openAccessVersion: number };

export function SettingsView({ onOpenShare }: { readonly onOpenShare: (objectId: string) => void }): ReactNode {
	const [snap, setSnap] = useState<ThingsSnapshot | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [query, setQuery] = useState("");
	const [scrollIndex, setScrollIndex] = useState(0);
	const [dialog, setDialog] = useState<ActiveDialog>({ kind: "none" });
	const [formName, setFormName] = useState("");
	const [formKind, setFormKind] = useState("document");
	const [formParentId, setFormParentId] = useState<string>("root-workspace");
	const [formPrivate, setFormPrivate] = useState(false);
	const [archiveConfirmName, setArchiveConfirmName] = useState("");
	const [archiveChecked, setArchiveChecked] = useState(false);
	const focusRestorerRef = useRef(createFocusRestorer());

	const loadSnapshot = async (): Promise<void> => {
		const res = await apiRequest<ThingsSnapshot>("GET", "/_ultron-roam/things-admin/snapshot");
		if (res.ok) {
			setSnap(res.data);
			setError(null);
			performance.mark("roam:settings:ready");
		} else {
			setError(res.message);
		}
	};

	useMountEffect(() => {
		void loadSnapshot();
	});

	const filteredObjects = useMemo(() => {
		if (!snap) return [];
		const q = query.trim().toLowerCase();
		if (!q) return snap.objects;
		return snap.objects.filter(
			(o) => o.name.toLowerCase().includes(q) || o.kind.toLowerCase().includes(q) || o.id.toLowerCase().includes(q),
		);
	}, [snap, query]);

	const objWindow = useMemo(
		() => computeSettingsWindow(filteredObjects, scrollIndex, 40),
		[filteredObjects, scrollIndex],
	);
	const memberWindow = useMemo(
		() => computeSettingsWindow(snap?.members ?? [], 0, 25),
		[snap?.members],
	);

	const openDialog = (next: ActiveDialog): void => {
		const active = document.activeElement;
		if (active instanceof HTMLElement) focusRestorerRef.current.capture(active);
		setError(null);
		setDialog(next);
	};

	const closeDialog = (): void => {
		setDialog({ kind: "none" });
		queueMicrotask(() => focusRestorerRef.current.restore());
	};

	const grantElevation = async (): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/elevation/grant", { ttlMs: 300000 });
		if (res.ok) await loadSnapshot();
		else setError(res.message);
	};

	const submitAdd = async (): Promise<void> => {
		if (!snap || dialog.kind !== "add") return;
		const parent = formParentId || null;
		const dup = validateSiblingName(snap.objects, parent, formName);
		if (!dup.ok) {
			setError(dup.error ?? "Invalid name");
			return;
		}
		if (formPrivate) {
			const elev = checkProtectedControl(snap.elevation, Date.now());
			if (!elev.allowed) {
				setError(elev.reason ?? "Elevation required");
				return;
			}
		}
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/objects", {
			name: formName,
			kind: formKind,
			parentId: parent,
			isPrivate: formPrivate,
			expectedAccessVersion: dialog.openAccessVersion,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		closeDialog();
		await loadSnapshot();
	};

	const submitManage = async (): Promise<void> => {
		if (!snap || dialog.kind !== "manage") return;
		const dup = validateSiblingName(snap.objects, dialog.obj.parentId, formName, dialog.obj.id);
		if (!dup.ok) {
			setError(dup.error ?? "Invalid name");
			return;
		}
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/objects/update", {
			id: dialog.obj.id,
			name: formName,
			kind: formKind,
			expectedAccessVersion: dialog.openAccessVersion,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		closeDialog();
		await loadSnapshot();
	};

	const submitMove = async (): Promise<void> => {
		if (!snap || dialog.kind !== "move") return;
		const targetParent = formParentId || null;
		if (wouldCreateMoveCycle(snap.objects, dialog.obj.id, targetParent)) {
			setError("Cannot move an object into itself or a descendant.");
			return;
		}
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/objects/move", {
			id: dialog.obj.id,
			newParentId: targetParent,
			expectedAccessVersion: dialog.openAccessVersion,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		closeDialog();
		await loadSnapshot();
	};

	const submitArchive = async (): Promise<void> => {
		if (!snap || dialog.kind !== "archive") return;
		const check = canConfirmArchive(archiveConfirmName, dialog.obj.name, archiveChecked, snap.elevation, Date.now());
		if (!check.ok) {
			setError(check.reason ?? "Confirmation required");
			return;
		}
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/objects/archive", {
			id: dialog.obj.id,
			confirmed: true,
			expectedAccessVersion: dialog.openAccessVersion,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		closeDialog();
		await loadSnapshot();
	};

	const moveSiblingOrder = async (obj: ObjectSummary, delta: -1 | 1): Promise<void> => {
		if (!snap) return;
		const siblings = snap.objects.filter((o) => o.parentId === obj.parentId);
		const idx = siblings.findIndex((o) => o.id === obj.id);
		const target = idx + delta;
		if (idx < 0 || target < 0 || target >= siblings.length) return;
		const nextIds = reorderIds(
			siblings.map((o) => o.id),
			idx,
			target,
		);
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/objects/reorder", {
			parentId: obj.parentId,
			orderedIds: nextIds,
		});
		if (res.ok) await loadSnapshot();
		else setError(res.message);
	};

	return (
		<section
			className="roam-card"
			data-testid="settings-view"
			data-object-count={snap?.objects.length ?? 0}
			data-member-count={snap?.members.length ?? 0}
		>
			<div className="roam-palette-header">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					Things Settings
				</h1>
				<div className="roam-keys-toolbar">
					<Button
						className="roam-btn"
						data-testid="settings-elevate-btn"
						onClick={() => void grantElevation()}
					>
						{snap?.elevation.active ? "Elevated" : "Unlock elevated controls"}
					</Button>
					<Button
						className="roam-btn roam-btn-primary"
						data-testid="settings-add-btn"
						onClick={() => {
							setFormName("");
							setFormKind("document");
							setFormParentId("root-workspace");
							setFormPrivate(false);
							openDialog({ kind: "add", openAccessVersion: snap?.accessVersion ?? 1 });
						}}
					>
						Add thing
					</Button>
				</div>
			</div>

			{error ? (
				<div className="roam-inline-error" role="alert" data-testid="settings-error">
					{error}
				</div>
			) : null}

			<div className="roam-files-toolbar">
				<input
					className="roam-files-input"
					data-testid="settings-search-input"
					placeholder="Filter objects by name or kind…"
					value={query}
					onChange={(e) => {
						setQuery(e.target.value);
						setScrollIndex(0);
					}}
				/>
				<span className="roam-palette-meta" data-testid="settings-counts">
					Objects: {snap?.objects.length ?? 0} · Members: {snap?.members.length ?? 0} · Showing {objWindow.items.length}
				</span>
			</div>

			<div className="roam-files-layout">
				<div className="roam-files-list-pane">
					<div className="roam-palette-header">
						<strong>Objects</strong>
						<div className="roam-keys-controls">
							<Button
								className="roam-btn"
								data-testid="settings-page-prev"
								disabled={objWindow.startIndex === 0}
								onClick={() => setScrollIndex((s) => Math.max(0, s - 40))}
							>
								Prev
							</Button>
							<Button
								className="roam-btn"
								data-testid="settings-page-next"
								disabled={objWindow.endIndex >= objWindow.totalCount}
								onClick={() => setScrollIndex((s) => s + 40)}
							>
								Next
							</Button>
						</div>
					</div>
					<ul className="roam-admin-list" data-testid="settings-object-list">
						{objWindow.items.map((obj) => (
							<li key={obj.id} className="roam-keys-row" data-testid={`settings-row-${obj.id}`}>
								<div>
									<div className="roam-keys-cmd-title">
										{obj.name} {obj.isPrivate ? <span className="roam-kbd">private</span> : null}
									</div>
									<div className="roam-keys-cmd-meta">
										{obj.kind} · role: {obj.effectiveRole} · order: {obj.orderIndex}
									</div>
								</div>
								<div className="roam-keys-controls">
									{obj.visibleActions.includes("edit") ? (
										<Button
											className="roam-btn"
											data-testid={`manage-btn-${obj.id}`}
											onClick={() => {
												setFormName(obj.name);
												setFormKind(obj.kind);
												openDialog({ kind: "manage", obj, openAccessVersion: snap?.accessVersion ?? 1 });
											}}
										>
											Manage
										</Button>
									) : null}
									{obj.visibleActions.includes("move") ? (
										<Button
											className="roam-btn"
											data-testid={`move-btn-${obj.id}`}
											onClick={() => {
												setFormParentId(obj.parentId ?? "");
												openDialog({ kind: "move", obj, openAccessVersion: snap?.accessVersion ?? 1 });
											}}
										>
											Move
										</Button>
									) : null}
									{obj.visibleActions.includes("reorder") ? (
										<>
											<Button className="roam-btn" onClick={() => void moveSiblingOrder(obj, -1)}>
												Up
											</Button>
											<Button className="roam-btn" onClick={() => void moveSiblingOrder(obj, 1)}>
												Down
											</Button>
										</>
									) : null}
									<Button
										className="roam-btn"
										data-testid={`open-share-btn-${obj.id}`}
										onClick={() => onOpenShare(obj.id)}
									>
										Share
									</Button>
									{obj.visibleActions.includes("archive") ? (
										<Button
											className="roam-btn"
											data-testid={`archive-btn-${obj.id}`}
											onClick={() => {
												setArchiveConfirmName("");
												setArchiveChecked(false);
												openDialog({ kind: "archive", obj, openAccessVersion: snap?.accessVersion ?? 1 });
											}}
										>
											Archive
										</Button>
									) : null}
								</div>
							</li>
						))}
					</ul>
				</div>

				<div className="roam-files-preview-pane">
					<strong>Members ({snap?.members.length ?? 0})</strong>
					<ul className="roam-admin-list" data-testid="settings-member-list">
						{memberWindow.items.map((m) => (
							<li key={m.personId} className="roam-keys-row">
								<span>{m.name}</span>
								<span className="roam-kbd">{m.role}</span>
							</li>
						))}
					</ul>
				</div>
			</div>

			{dialog.kind !== "none" ? (
				<div className="roam-modal-backdrop" role="dialog" aria-modal="true" data-testid={`dialog-${dialog.kind}`}>
					<div className="roam-settings-panel">
						<div className="roam-palette-header">
							<h2>
								{dialog.kind === "add"
									? "Add Thing"
									: dialog.kind === "manage"
										? `Manage ${dialog.obj.name}`
										: dialog.kind === "move"
											? `Move ${dialog.obj.name}`
											: `Archive ${dialog.obj.name}`}
							</h2>
							<Button className="roam-btn" data-testid="dialog-close-btn" onClick={closeDialog}>
								Close
							</Button>
						</div>

						{dialog.kind === "add" || dialog.kind === "manage" ? (
							<div className="roam-admin-stack">
								<label>
									Name
									<input
										className="roam-files-input"
										data-testid="dialog-name-input"
										value={formName}
										onChange={(e) => setFormName(e.target.value)}
									/>
								</label>
								<label>
									Kind
									<select
										className="roam-files-select"
										data-testid="dialog-kind-select"
										value={formKind}
										onChange={(e) => setFormKind(e.target.value)}
									>
										{(snap?.kinds ?? []).map((k) => (
											<option key={k.id} value={k.id}>
												{k.title}
											</option>
										))}
									</select>
								</label>
								{dialog.kind === "add" ? (
									<label className="roam-files-checkbox">
										<input
											type="checkbox"
											checked={formPrivate}
											onChange={(e) => setFormPrivate(e.target.checked)}
										/>
										Private child (requires elevation)
									</label>
								) : null}
								<Button
									className="roam-btn roam-btn-primary"
									data-testid="dialog-submit-btn"
									onClick={() => void (dialog.kind === "add" ? submitAdd() : submitManage())}
								>
									Save
								</Button>
							</div>
						) : null}

						{dialog.kind === "move" ? (
							<div className="roam-admin-stack">
								<label>
									Destination parent
									<select
										className="roam-files-select"
										data-testid="dialog-move-parent"
										value={formParentId}
										onChange={(e) => setFormParentId(e.target.value)}
									>
										<option value="">(Root)</option>
										{(snap?.objects ?? []).slice(0, 100).map((o) => (
											<option key={o.id} value={o.id}>
												{o.name}
											</option>
										))}
									</select>
								</label>
								<Button className="roam-btn roam-btn-primary" data-testid="dialog-submit-btn" onClick={() => void submitMove()}>
									Move object
								</Button>
							</div>
						) : null}

						{dialog.kind === "archive" ? (
							<div className="roam-admin-stack">
								<p>Archiving removes this object from active workspaces. Type "{dialog.obj.name}" to confirm.</p>
								<input
									className="roam-files-input"
									data-testid="archive-confirm-input"
									value={archiveConfirmName}
									onChange={(e) => setArchiveConfirmName(e.target.value)}
								/>
								<label className="roam-files-checkbox">
									<input
										type="checkbox"
										data-testid="archive-confirm-checkbox"
										checked={archiveChecked}
										onChange={(e) => setArchiveChecked(e.target.checked)}
									/>
									I understand this action archives the object
								</label>
								<Button
									className="roam-btn roam-btn-primary"
									data-testid="archive-confirm-submit"
									onClick={() => void submitArchive()}
								>
									Confirm archive
								</Button>
							</div>
						) : null}
					</div>
				</div>
			) : null}
		</section>
	);
}
