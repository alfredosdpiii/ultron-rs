import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const SDK_V1 = path.resolve(WEB_ROOT, "../../packages/roam-sdk/src/v1");

const ALIASES = {
	"@ultron/roam/v1": path.join(SDK_V1, "index.ts"),
	"@ultron/roam/v1/web": path.join(SDK_V1, "web.ts"),
	"@ultron/roam/v1/web/kit": path.join(SDK_V1, "web-kit.ts"),
};

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (Object.prototype.hasOwnProperty.call(ALIASES, specifier)) {
			return { url: pathToFileURL(ALIASES[specifier]).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const {
	MIN_RATIO_BP,
	MAX_RATIO_BP,
	createInitialLayout,
	defaultChatChip,
	defaultFilesChip,
	collectLeaves,
	findLeaf,
	findSplit,
	canDropNode,
	validateTreeInvariants,
	splitPane,
	moveChip,
	resizeSplit,
	closePane,
	recoverDeletedPane,
	focusPane,
	focusAdjacentPane,
	cycleChip,
	selectChipByIndex,
	toggleZoomPane,
	phoneNavigateToPane,
	phoneBack,
	buildDeviceLayoutKey,
	serializeLayout,
	deserializeLayout,
} = await import("../src/panes/tree.ts");

const {
	CODING_WORKSPACE_KIND,
	CODING_PROJECT_KIND,
	createDefaultCodingWorkspace,
	orderRail,
	toggleProjectFold,
	toggleProjectPin,
	reorderProject,
	updateProjectSettings,
	archiveProject,
	createSessionInProject,
	parseCodingPath,
	resolveCodingRoute,
	formatCodingRouteUrl,
	applyReconnectSync,
	mergeSimultaneousViewerPresence,
	presenceForProject,
} = await import("../src/projects/model.ts");

test("tree invariants hold across nested splits, chip moves, and collapse", () => {
	let state = createInitialLayout([defaultChatChip("s1"), defaultFilesChip("f1")]);
	assert.equal(validateTreeInvariants(state).ok, true);

	state = splitPane(state, "pane-1", "horizontal", {
		id: "chip-term",
		kind: "session",
		title: "Terminal",
		resourceId: "term-1",
		closable: true,
	});
	state = splitPane(state, state.focusedPaneId, "vertical", {
		id: "chip-preview",
		kind: "preview",
		title: "Preview",
		resourceId: "prev-1",
		closable: true,
	});
	assert.equal(collectLeaves(state.root).length, 3);
	assert.equal(validateTreeInvariants(state).ok, true);

	const moved = moveChip(state, "pane-1", "chip-files", state.focusedPaneId, "center");
	assert.equal(moved.ok, true);
	state = moved.state;
	assert.equal(validateTreeInvariants(state).ok, true);
	assert.ok(findLeaf(state.root, state.focusedPaneId)?.chips.some((c) => c.id === "chip-files"));

	const closed = closePane(state, state.focusedPaneId);
	assert.equal(collectLeaves(closed.root).length, 2);
	assert.equal(validateTreeInvariants(closed).ok, true);
	assert.ok(findLeaf(closed.root, closed.focusedPaneId));
});

test("impossible drops are rejected without mutating tree", () => {
	let state = createInitialLayout([defaultChatChip("s1")]);
	state = splitPane(state, "pane-1", "horizontal");
	assert.equal(state.root.type, "split");

	const selfDrop = canDropNode(state.root, "pane-1", "pane-1");
	assert.equal(selfDrop.ok, false);

	const ancestorDrop = canDropNode(state.root, state.root.id, "pane-1");
	assert.equal(ancestorDrop.ok, false);

	const soleChipSelf = moveChip(state, "pane-1", "chip-chat", "pane-1", "right");
	assert.equal(soleChipSelf.ok, false);
	assert.equal(soleChipSelf.state, state);
});

test("width minimum and ratio bounds clamp split resizes cleanly", () => {
	let state = createInitialLayout([defaultChatChip("s1")]);
	state = splitPane(state, "pane-1", "horizontal");
	const splitId = state.root.id;

	state = resizeSplit(state, splitId, 100);
	assert.equal(findSplit(state.root, splitId)?.ratioBp, MIN_RATIO_BP);

	state = resizeSplit(state, splitId, 9900);
	assert.equal(findSplit(state.root, splitId)?.ratioBp, MAX_RATIO_BP);

	state = resizeSplit(state, splitId, 1000, 800);
	assert.equal(findSplit(state.root, splitId)?.ratioBp, 2500);

	state = resizeSplit(state, splitId, 9000, 800);
	assert.equal(findSplit(state.root, splitId)?.ratioBp, 7500);
	assert.equal(validateTreeInvariants(state).ok, true);
});

test("keyboard navigation, chip cycling, zoom, and phone back stack", () => {
	let state = createInitialLayout([defaultChatChip("s1"), defaultFilesChip("f1")]);
	state = splitPane(state, "pane-1", "horizontal");
	const rightId = state.focusedPaneId;

	state = focusAdjacentPane(state, "left");
	assert.equal(state.focusedPaneId, "pane-1");

	state = focusAdjacentPane(state, "right");
	assert.equal(state.focusedPaneId, rightId);

	state = focusPane(state, "pane-1");
	state = cycleChip(state, 1);
	assert.equal(findLeaf(state.root, "pane-1")?.activeChipId, "chip-files");
	state = selectChipByIndex(state, 1);
	assert.equal(findLeaf(state.root, "pane-1")?.activeChipId, "chip-chat");

	state = toggleZoomPane(state, "pane-1");
	assert.equal(state.zoomedPaneId, "pane-1");
	state = toggleZoomPane(state, "pane-1");
	assert.equal(state.zoomedPaneId, null);

	state = phoneNavigateToPane(state, rightId);
	const back = phoneBack(state);
	assert.equal(back.restoredPaneId, "pane-1");
	assert.equal(back.state.focusedPaneId, "pane-1");
	assert.equal(validateTreeInvariants(back.state).ok, true);
});

test("deleted pane recovery and corrupt persisted layout repair", () => {
	let state = createInitialLayout([defaultChatChip("s1")]);
	state = splitPane(state, "pane-1", "horizontal");
	const secondId = state.focusedPaneId;

	const recovered = recoverDeletedPane(state, secondId);
	assert.equal(collectLeaves(recovered.root).length, 1);
	assert.equal(recovered.focusedPaneId, "pane-1");
	assert.equal(validateTreeInvariants(recovered).ok, true);

	const raw = serializeLayout(state);
	const restored = deserializeLayout(raw);
	assert.equal(collectLeaves(restored.root).length, 2);
	assert.equal(validateTreeInvariants(restored).ok, true);

	const corrupt = deserializeLayout(
		JSON.stringify({
			root: {
				type: "split",
				id: "s1",
				axis: "horizontal",
				ratioBp: 50,
				first: { type: "leaf", id: "p1", chips: [defaultChatChip("c1")], activeChipId: "missing" },
				second: { type: "leaf", id: "p1", chips: [defaultChatChip("c1")], activeChipId: "chip-chat" },
			},
			focusedPaneId: "deleted-pane",
			phoneStack: ["deleted-pane"],
		}),
	);
	assert.equal(validateTreeInvariants(corrupt).ok, true);
	assert.equal(collectLeaves(corrupt.root).length, 1);
});

test("coding workspace: empty project, archived place, saved URL, rail ordering, settings", () => {
	let ws = createDefaultCodingWorkspace("dev-a");
	assert.equal(ws.workspaceKind, CODING_WORKSPACE_KIND);
	assert.equal(ws.projects[0]?.kind, CODING_PROJECT_KIND);

	const rail = orderRail(ws.projects);
	assert.equal(rail.activeProjects[0]?.id, "proj-roam");
	assert.equal(rail.pinnedSessions.length, 1);
	assert.equal(rail.archivedProjects.length, 1);

	const emptyRoute = resolveCodingRoute(ws, "/coding/projects/proj-empty");
	assert.equal(emptyRoute.projectId, "proj-empty");
	assert.equal(emptyRoute.sessionId, null);
	assert.equal(emptyRoute.recovered, false);

	ws = createSessionInProject(ws, "proj-empty", "First sandbox session", 1798642900000);
	assert.equal(ws.activeProjectId, "proj-empty");
	assert.ok(ws.activeSessionId);

	const archivedRoute = resolveCodingRoute(ws, "/coding/projects/proj-archived/sessions/sess-old");
	assert.equal(archivedRoute.recovered, true);
	assert.equal(archivedRoute.projectId, "proj-roam");
	assert.ok(archivedRoute.notice?.includes("archived"));

	const savedUrl = formatCodingRouteUrl("proj-roam", "sess-files", "pane-2");
	const parsed = parseCodingPath(savedUrl.split("?")[0] ?? "", `?${savedUrl.split("?")[1] ?? ""}`);
	assert.equal(parsed.projectId, "proj-roam");
	assert.equal(parsed.sessionId, "sess-files");
	assert.equal(parsed.paneId, "pane-2");

	ws = updateProjectSettings(ws, "proj-roam", { startFolder: "/srv/roam", isPrivate: true });
	assert.equal(ws.projects.find((p) => p.id === "proj-roam")?.settings.startFolder, "/srv/roam");

	ws = toggleProjectFold(ws, "proj-roam");
	assert.equal(ws.projects.find((p) => p.id === "proj-roam")?.folded, true);
	ws = toggleProjectPin(ws, "proj-empty");
	ws = reorderProject(ws, "proj-empty", 0);
	assert.equal(ws.projects.find((p) => p.id === "proj-empty")?.orderIndex, 0);
});

test("reconnection and simultaneous viewers preserve per-device layout isolation", () => {
	let ws = createDefaultCodingWorkspace("device-desktop-1");
	const keyA = buildDeviceLayoutKey("device-desktop-1", "proj-roam:sess-layout", false);
	const keyB = buildDeviceLayoutKey("device-phone-2", "proj-roam:sess-layout", true);
	assert.notEqual(keyA, keyB);

	ws = mergeSimultaneousViewerPresence(ws, {
		viewerId: "viewer-carol",
		name: "Carol",
		status: "active",
		projectId: "proj-roam",
		sessionId: "sess-layout",
		paneId: "pane-3",
		lastSeenMs: 1798642950000,
	});
	assert.equal(presenceForProject(ws.presence, "proj-roam").length, 3);

	const archivedWs = archiveProject(ws, "proj-roam");
	const synced = applyReconnectSync(ws, {
		projects: archivedWs.projects,
		presence: ws.presence,
		revision: ws.revision + 5,
	});
	assert.equal(synced.connected, true);
	assert.equal(synced.activeProjectId, "proj-empty");
	assert.ok(synced.notice?.includes("reconnect"));
});
