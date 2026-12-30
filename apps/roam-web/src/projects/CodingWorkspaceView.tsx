import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { useI18n } from "../i18n_hook/index.ts";
import type { MessageTranslator } from "@ultron/roam/v1/web";
import { PaneLayoutView } from "../panes/PaneLayoutView.tsx";
import { TerminalPaneView } from "../xterm/TerminalPaneView.tsx";
import {
	type DropZone,
	type LayoutState,
	PHONE_BREAKPOINT_PX,
	type PaneAxis,
	type PaneChip,
	type PaneChipKind,
	type PaneLeaf,
	addChipToPane,
	buildDeviceLayoutKey,
	closeChip,
	closePane,
	cycleChip,
	defaultChatChip,
	defaultFilesChip,
	deserializeLayout,
	focusAdjacentPane,
	focusPane,
	moveChip,
	phoneBack,
	phoneNavigateToPane,
	resizeSplit,
	selectChip,
	serializeLayout,
	splitPane,
	toggleZoomPane,
} from "../panes/tree.ts";
import {
	type CodingProject,
	type CodingWorkspaceState,
	type ProjectSession,
	createDefaultCodingWorkspace,
	createSessionInProject,
	formatCodingRouteUrl,
	orderRail,
	presenceForProject,
	resolveCodingRoute,
	toggleProjectFold,
	toggleProjectPin,
	updateProjectSettings,
} from "./model.ts";

export type CodingWorkspaceViewProps = {
	readonly routePath: string;
	readonly routeSearch?: string;
	readonly onNavigate: (href: string) => void;
};

type LayoutEntry = {
	readonly token: string;
	readonly layout: LayoutState;
};

type SurfaceContext = {
	readonly pane: PaneLeaf;
	readonly activeProject: CodingProject | null;
	readonly activeSession: ProjectSession | null;
	readonly t: MessageTranslator;
	readonly draft: string;
	readonly onDraftChange: (value: string) => void;
	readonly onUpdateSettings: (projectId: string, patch: Partial<CodingProject["settings"]>) => void;
};

function readDeviceId(): string {
	const fallback = "device-browser-1";
	if (typeof window === "undefined") return fallback;
	const existing = window.localStorage.getItem("roam.device.id");
	if (existing) return existing;
	window.localStorage.setItem("roam.device.id", fallback);
	return fallback;
}

function buildLayoutEntry(storageKey: string, sessionId: string | null, paneId: string | null): LayoutEntry {
	const fallback = [defaultChatChip(sessionId ?? "session-1"), defaultFilesChip("workspace-files")];
	const raw = typeof window !== "undefined" ? window.localStorage.getItem(storageKey) : null;
	const loaded = deserializeLayout(raw, fallback);
	const layout = paneId ? focusPane(loaded, paneId, false) : loaded;
	return { token: `${storageKey}:${paneId ?? ""}`, layout };
}

function saveLayoutToStorage(storageKey: string, layout: LayoutState): boolean {
	if (typeof window === "undefined") return false;
	window.localStorage.setItem(storageKey, serializeLayout(layout));
	return true;
}

function applyPaneKeyCommand(prev: LayoutState, key: string): LayoutState {
	switch (key) {
		case "ArrowLeft":
			return focusAdjacentPane(prev, "left");
		case "ArrowRight":
			return focusAdjacentPane(prev, "right");
		case "ArrowUp":
			return focusAdjacentPane(prev, "up");
		case "ArrowDown":
			return focusAdjacentPane(prev, "down");
		case "\\":
			return splitPane(prev, prev.focusedPaneId, "horizontal");
		case "-":
			return splitPane(prev, prev.focusedPaneId, "vertical");
		case "w":
			return closePane(prev, prev.focusedPaneId);
		case "z":
			return toggleZoomPane(prev, prev.focusedPaneId);
		case "[":
			return cycleChip(prev, -1);
		case "]":
			return cycleChip(prev, 1);
		default:
			return prev;
	}
}

function ProjectSettingsCard({
	project,
	t,
	onUpdate,
}: {
	readonly project: CodingProject;
	readonly t: MessageTranslator;
	readonly onUpdate: (patch: Partial<CodingProject["settings"]>) => void;
}): ReactNode {
	return (
		<div className="roam-coding-settings" data-testid={`project-settings-${project.id}`}>
			<h3>{t("pi.coding.settingsTitle", { project: project.name })}</h3>
			<label className="roam-field">
				<span>{t("pi.coding.startFolder")}</span>
				<input
					className="roam-input"
					data-testid="project-setting-folder"
					value={project.settings.startFolder}
					onChange={(e) => onUpdate({ startFolder: e.target.value })}
				/>
			</label>
			<label className="roam-field">
				<span>{t("pi.coding.defaultModel")}</span>
				<input
					className="roam-input"
					data-testid="project-setting-model"
					value={project.settings.defaultModel}
					onChange={(e) => onUpdate({ defaultModel: e.target.value })}
				/>
			</label>
			<label className="roam-checkbox-row">
				<input
					type="checkbox"
					checked={project.settings.isPrivate}
					onChange={(e) => onUpdate({ isPrivate: e.target.checked })}
				/>
				<span>{t("pi.coding.privateProject")}</span>
			</label>
		</div>
	);
}

function ChatDraftField({ t, draft, onDraftChange }: Pick<SurfaceContext, "t" | "draft" | "onDraftChange">): ReactNode {
	return (
		<label className="roam-field roam-coding-draft">
			<span>{t("pi.coding.draftLabel")}</span>
			<textarea
				className="roam-input"
				rows={2}
				data-testid="coding-draft-input"
				placeholder={t("pi.coding.draftPlaceholder")}
				value={draft}
				onChange={(e) => onDraftChange(e.target.value)}
			/>
		</label>
	);
}

function renderChatSurface(ctx: SurfaceContext): ReactNode {
	const projName = ctx.activeProject?.name ?? ctx.t("pi.coding.title");
	return (
		<div className="roam-pane-surface" data-testid={`surface-chat-${ctx.pane.id}`}>
			<h3>{ctx.activeSession ? ctx.activeSession.title : ctx.t("pi.coding.startIn", { project: projName })}</h3>
			{ctx.activeSession ? (
				<p className="roam-muted" data-testid={`surface-chat-meta-${ctx.pane.id}`}>
					{ctx.t("pi.coding.sessionMeta", {
						project: projName,
						model: ctx.activeProject?.settings.defaultModel ?? "",
						status: ctx.activeSession.status,
					})}
				</p>
			) : (
				<p className="roam-muted">{ctx.t("pi.coding.noSessions")}</p>
			)}
			<ChatDraftField t={ctx.t} draft={ctx.draft} onDraftChange={ctx.onDraftChange} />
		</div>
	);
}

function renderFilesSurface(ctx: SurfaceContext): ReactNode {
	const projName = ctx.activeProject?.name ?? ctx.t("pi.coding.title");
	const folder = ctx.activeProject?.settings.startFolder ?? "/workspace";
	return (
		<div className="roam-pane-surface" data-testid={`surface-files-${ctx.pane.id}`}>
			<h3>{ctx.t("pi.coding.filesHeading", { project: projName })}</h3>
			<p className="roam-muted">{ctx.t("pi.coding.folderLabel", { folder })}</p>
			<ul className="roam-pane-file-list">
				<li>src/panes/tree.ts</li>
				<li>src/projects/model.ts</li>
				<li>specs/roam_layout/Layout.tla</li>
			</ul>
		</div>
	);
}

function renderSettingsSurface(ctx: SurfaceContext): ReactNode {
	if (!ctx.activeProject) {
		return <p className="roam-muted">{ctx.t("pi.coding.selectProject")}</p>;
	}
	const projectId = ctx.activeProject.id;
	return (
		<ProjectSettingsCard
			project={ctx.activeProject}
			t={ctx.t}
			onUpdate={(patch) => ctx.onUpdateSettings(projectId, patch)}
		/>
	);
}

function renderTerminalSurface(ctx: SurfaceContext): ReactNode {
	const activeChip = ctx.pane.chips.find((c) => c.id === ctx.pane.activeChipId);
	const terminalId = activeChip && activeChip.resourceId !== "default-terminal" ? activeChip.resourceId : undefined;
	return <TerminalPaneView terminalId={terminalId} />;
}

const SURFACE_RENDERERS: Readonly<Record<PaneChipKind, (ctx: SurfaceContext) => ReactNode>> = {
	chat: renderChatSurface,
	files: renderFilesSurface,
	session: renderChatSurface,
	preview: renderFilesSurface,
	settings: renderSettingsSurface,
	terminal: renderTerminalSurface,
};

type CodingRailProps = {
	readonly workspace: CodingWorkspaceState;
	readonly onSelectProject: (projectId: string) => void;
	readonly onSelectSession: (projectId: string, sessionId: string) => void;
	readonly onToggleFold: (projectId: string) => void;
	readonly onTogglePin: (projectId: string) => void;
	readonly onNewSession: (projectId: string) => void;
};

function CodingRail(p: CodingRailProps): ReactNode {
	const rail = orderRail(p.workspace.projects);

	return (
		<aside className="roam-coding-rail" aria-label="Coding projects" data-testid="coding-rail">
			{rail.pinnedSessions.length > 0 ? (
				<div className="roam-coding-rail-section" data-testid="rail-pinned-section">
					<div className="roam-coding-rail-heading">Pinned</div>
					{rail.pinnedSessions.map((sess) => (
						<button
							key={sess.id}
							type="button"
							className={
								p.workspace.activeSessionId === sess.id
									? "roam-coding-rail-item roam-coding-rail-item-active"
									: "roam-coding-rail-item"
							}
							data-testid={`rail-pinned-${sess.id}`}
							onClick={() => p.onSelectSession(sess.projectId, sess.id)}
						>
							<span>{sess.title}</span>
							<span className="roam-presence-pill">{sess.status}</span>
						</button>
					))}
				</div>
			) : null}

			<div className="roam-coding-rail-section" data-testid="rail-projects-section">
				<div className="roam-coding-rail-heading">Projects</div>
				{rail.activeProjects.map((project) => {
					const badges = presenceForProject(p.workspace.presence, project.id);
					return (
						<div key={project.id} className="roam-coding-project-group" data-testid={`rail-project-${project.id}`}>
							<div className="roam-coding-project-row">
								<button
									type="button"
									className="roam-coding-fold-btn"
									aria-label={project.folded ? `Expand ${project.name}` : `Collapse ${project.name}`}
									onClick={() => p.onToggleFold(project.id)}
								>
									{project.folded ? "▸" : "▾"}
								</button>
								<button
									type="button"
									className={
										p.workspace.activeProjectId === project.id
											? "roam-coding-project-btn roam-coding-rail-item-active"
											: "roam-coding-project-btn"
									}
									data-testid={`select-project-${project.id}`}
									onClick={() => p.onSelectProject(project.id)}
								>
									<span>{project.name}</span>
									{badges.length > 0 ? (
										<span className="roam-presence-pill" data-testid={`presence-${project.id}`}>
											{badges.length} live
										</span>
									) : null}
								</button>
								<button
									type="button"
									className="roam-coding-pin-btn"
									title={project.pinned ? "Unpin project" : "Pin project"}
									onClick={() => p.onTogglePin(project.id)}
								>
									{project.pinned ? "★" : "☆"}
								</button>
							</div>
							{!project.folded ? (
								<div className="roam-coding-session-list">
									{project.sessions.length === 0 ? (
										<div className="roam-coding-empty-row" data-testid={`empty-project-${project.id}`}>
											<span>No sessions yet</span>
											<Button
												className="roam-btn roam-pane-action-btn"
												data-testid={`start-session-${project.id}`}
												onClick={() => p.onNewSession(project.id)}
											>
												New session
											</Button>
										</div>
									) : (
										project.sessions.map((sess) => (
											<button
												key={sess.id}
												type="button"
												className={
													p.workspace.activeSessionId === sess.id
														? "roam-coding-rail-item roam-coding-rail-item-active"
														: "roam-coding-rail-item"
												}
												data-testid={`rail-session-${sess.id}`}
												onClick={() => p.onSelectSession(project.id, sess.id)}
											>
												<span>{sess.title}</span>
												{sess.unread ? <span className="roam-unread-dot" aria-label="Unread" /> : null}
											</button>
										))
									)}
								</div>
							) : null}
						</div>
					);
				})}
			</div>
		</aside>
	);
}

export function CodingWorkspaceView({ routePath, routeSearch, onNavigate }: CodingWorkspaceViewProps): ReactNode {
	const effectiveSearch = routeSearch ?? (typeof window !== "undefined" ? window.location.search : "");
	const [workspace, setWorkspace] = useState<CodingWorkspaceState>(() => createDefaultCodingWorkspace(readDeviceId()));
	const [isPhone, setIsPhone] = useState<boolean>(() =>
		typeof window !== "undefined" ? window.innerWidth <= PHONE_BREAKPOINT_PX : false,
	);
	const t = useI18n();
	const [showRailOnPhone, setShowRailOnPhone] = useState(false);
	const [draft, setDraft] = useState("");

	const resolved = resolveCodingRoute(workspace, routePath, effectiveSearch);
	const activeProject = workspace.projects.find((p) => p.id === resolved.projectId) ?? null;
	const activeSession = activeProject?.sessions.find((s) => s.id === resolved.sessionId) ?? null;
	const storageKey = buildDeviceLayoutKey(
		workspace.deviceId,
		`${activeProject?.id ?? "none"}:${activeSession?.id ?? "none"}`,
		false,
	);
	const syncToken = `${storageKey}:${resolved.paneId ?? ""}`;

	const [layoutState, setLayoutState] = useState<LayoutEntry>(() =>
		buildLayoutEntry(storageKey, activeSession?.id ?? null, resolved.paneId),
	);

	if (layoutState.token !== syncToken) {
		setLayoutState(buildLayoutEntry(storageKey, activeSession?.id ?? null, resolved.paneId));
	}

	useMountEffect(() => {
		const onResize = (): void => {
			setIsPhone(window.innerWidth <= PHONE_BREAKPOINT_PX);
		};
		window.addEventListener("resize", onResize);
		return () => window.removeEventListener("resize", onResize);
	});

	const commitLayout = (updater: (prev: LayoutState) => LayoutState): void => {
		setLayoutState((prev) => {
			const next = updater(prev.layout);
			saveLayoutToStorage(storageKey, next);
			return { token: prev.token, layout: next };
		});
	};

	const handleSelectProject = (projectId: string): void => {
		const proj = workspace.projects.find((p) => p.id === projectId);
		const firstSess = proj?.sessions[0]?.id ?? null;
		setWorkspace((prev) => ({ ...prev, activeProjectId: projectId, activeSessionId: firstSess, notice: null }));
		setShowRailOnPhone(false);
		onNavigate(formatCodingRouteUrl(projectId, firstSess));
	};

	const handleSelectSession = (projectId: string, sessionId: string): void => {
		setWorkspace((prev) => ({ ...prev, activeProjectId: projectId, activeSessionId: sessionId, notice: null }));
		setShowRailOnPhone(false);
		onNavigate(formatCodingRouteUrl(projectId, sessionId));
	};

	const handlePhoneBack = (): void => {
		const res = phoneBack(layoutState.layout);
		if (res.restoredPaneId) {
			saveLayoutToStorage(storageKey, res.state);
			setLayoutState({ token: syncToken, layout: res.state });
			return;
		}
		if (activeSession && activeProject) {
			setWorkspace((prev) => ({ ...prev, activeSessionId: null }));
			onNavigate(formatCodingRouteUrl(activeProject.id));
		}
	};

	const openSettingsChip = (): void => {
		if (!activeProject) return;
		commitLayout((prev) =>
			addChipToPane(prev, prev.focusedPaneId, {
				id: `chip-settings-${activeProject.id}`,
				kind: "settings",
				title: "Settings",
				resourceId: activeProject.id,
				closable: true,
			}),
		);
	};

	const notice = resolved.notice ?? workspace.notice;

	return (
		<section className="roam-coding-workspace" data-testid="coding-workspace" data-viewport-mode={isPhone ? "phone" : "desktop"}>
			<header className="roam-coding-topbar">
				<div className="roam-coding-title-group">
					<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
						{activeProject ? activeProject.name : "Coding"}
					</h1>
					<span className="roam-muted" data-testid="coding-active-session">
						{activeSession ? activeSession.title : "No session"}
					</span>
				</div>
				<div className="roam-coding-toolbar">
					{isPhone ? (
						<Button className="roam-btn" data-testid="phone-rail-toggle" onClick={() => setShowRailOnPhone((v) => !v)}>
							{showRailOnPhone ? "Hide projects" : "Projects"}
						</Button>
					) : null}
					<Button
						className="roam-btn"
						data-testid="coding-split-h-btn"
						onClick={() => commitLayout((prev) => splitPane(prev, prev.focusedPaneId, "horizontal"))}
					>
						Split right
					</Button>
					<Button
						className="roam-btn"
						data-testid="coding-split-v-btn"
						onClick={() => commitLayout((prev) => splitPane(prev, prev.focusedPaneId, "vertical"))}
					>
						Split down
					</Button>
					<Button className="roam-btn" data-testid="coding-settings-chip-btn" onClick={openSettingsChip}>
						Project settings
					</Button>
				</div>
			</header>

			{notice ? (
				<div className="roam-banner" role="status" data-testid="coding-recovery-notice">
					{notice}
				</div>
			) : null}

			<div className="roam-coding-body">
				{!isPhone || showRailOnPhone ? (
					<CodingRail
						workspace={workspace}
						onSelectProject={handleSelectProject}
						onSelectSession={handleSelectSession}
						onToggleFold={(id) => setWorkspace((prev) => toggleProjectFold(prev, id))}
						onTogglePin={(id) => setWorkspace((prev) => toggleProjectPin(prev, id))}
						onNewSession={(id) => setWorkspace((prev) => createSessionInProject(prev, id, "New session"))}
					/>
				) : null}

				<div className="roam-coding-stage">
					<PaneLayoutView
						layout={layoutState.layout}
						isPhone={isPhone}
						onSplit={(paneId: string, axis: PaneAxis) => commitLayout((prev) => splitPane(prev, paneId, axis))}
						onSelectChip={(paneId: string, chipId: string) => commitLayout((prev) => selectChip(prev, paneId, chipId))}
						onCloseChip={(paneId: string, chipId: string) => commitLayout((prev) => closeChip(prev, paneId, chipId))}
						onClosePane={(paneId: string) => commitLayout((prev) => closePane(prev, paneId))}
						onFocusPane={(paneId: string) =>
							commitLayout((prev) => (isPhone ? phoneNavigateToPane(prev, paneId) : focusPane(prev, paneId, true)))
						}
						onMoveChip={(from: string, chipId: string, to: string, zone: DropZone) =>
							commitLayout((prev) => moveChip(prev, from, chipId, to, zone).state)
						}
						onResizeSplit={(splitId: string, ratioBp: number, containerPx: number) =>
							commitLayout((prev) => resizeSplit(prev, splitId, ratioBp, containerPx))
						}
						onToggleZoom={(paneId: string) => commitLayout((prev) => toggleZoomPane(prev, paneId))}
						onPhoneBack={handlePhoneBack}
						onKeyCommand={(key: string) => commitLayout((prev) => applyPaneKeyCommand(prev, key))}
						renderChipContent={(pane: PaneLeaf, chip: PaneChip) =>
							SURFACE_RENDERERS[chip.kind]({
								pane,
								activeProject,
								activeSession,
								t,
								draft,
								onDraftChange: setDraft,
								onUpdateSettings: (pid, patch) => setWorkspace((prev) => updateProjectSettings(prev, pid, patch)),
							})
						}
					/>
				</div>
			</div>
		</section>
	);
}
