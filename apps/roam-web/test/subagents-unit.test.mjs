import assert from "node:assert/strict";
import test from "node:test";
import {
	applyChildStarted,
	applyChildrenSnapshot,
	createSubagentsState,
	formatElapsedMs,
	isTerminalState,
	selectPane,
	summarizeInheritedPermissions,
} from "../src/subagents/model.ts";

function sampleChild(id, overrides = {}) {
	return {
		childId: id,
		childSessionId: `sess-${id}`,
		parentSessionId: "main-1",
		name: `worker-${id}`,
		task: `task for ${id}`,
		depth: 1,
		maxDepth: 3,
		scopeGrants: ["read"],
		parentGrants: ["read", "edit"],
		leaseEpoch: 1,
		state: "running",
		lineage: {
			rootSessionId: "main-1",
			parentSessionId: "main-1",
			ancestors: ["main-1"],
			depth: 1,
			maxDepth: 3,
			forkedFromEntryId: "entry-1",
		},
		createdAtMs: 1000,
		updatedAtMs: 1000,
		costNotice: "Scoped child runs under parent lease",
		collectCount: 0,
		...overrides,
	};
}

test("pane switching isolates main and child panes and falls back safely", () => {
	let st = createSubagentsState("main-1");
	st = applyChildStarted(st, sampleChild("c1"));
	st = applyChildStarted(st, sampleChild("c2"));
	assert.equal(st.activePaneId, "main");

	st = selectPane(st, "c1");
	assert.equal(st.activePaneId, "c1");

	st = selectPane(st, "c2");
	assert.equal(st.activePaneId, "c2");

	st = selectPane(st, "nonexistent");
	assert.equal(st.activePaneId, "main");
});

test("reconciliation deduplicates and counts terminal transitions once", () => {
	let st = createSubagentsState("main-1");
	st = applyChildStarted(st, sampleChild("c1", { state: "running" }));

	const cancelled = sampleChild("c1", {
		state: "cancelled",
		resultRef: {
			resultId: "res-c1",
			childId: "c1",
			childSessionId: "sess-c1",
			status: "cancelled",
			summary: "parent cancelled",
			finishedAtMs: 1200,
			elapsedMs: 200,
		},
	});
	const status = { totalChildren: 1, activeRunning: 0, activeTasks: 0, orphanRunning: 0 };

	st = applyChildrenSnapshot(st, [cancelled, cancelled], status);
	assert.equal(st.children.length, 1);
	assert.equal(st.terminalTransitions.c1, 1);

	st = applyChildrenSnapshot(st, [cancelled], status);
	assert.equal(st.terminalTransitions.c1, 1);
	assert.equal(isTerminalState("cancelled"), true);
	assert.equal(isTerminalState("running"), false);
});

test("formatting helpers summarize elapsed time and inherited permissions", () => {
	assert.equal(formatElapsedMs(250), "250ms");
	assert.equal(formatElapsedMs(2500), "2.5s");
	assert.equal(formatElapsedMs(125000), "2m 5s");
	const summary = summarizeInheritedPermissions(sampleChild("c1"));
	assert.equal(summary, "1/2 parent grants: read");
});
