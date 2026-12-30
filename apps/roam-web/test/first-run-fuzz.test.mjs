import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const model = await import(pathToFileURL(path.join(WEB_ROOT, "src/first_run/model.ts")).href);

function createRng(seed) {
	let s = seed >>> 0;
	return () => {
		s = (s + 0x6d2b79f5) >>> 0;
		let t = Math.imul(s ^ (s >>> 15), 1 | s);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}

function pick(rng, list) {
	return list[Math.floor(rng() * list.length)];
}

test("first-run stateful fuzzer: 64 seeds x 260 ops (>= 16,640 ops) preserve all 4 invariants", () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 260;
	let totalOps = 0;

	for (let seed = 1; seed <= SEEDS; seed += 1) {
		const rng = createRng(seed * 9973 + 17);
		let role = rng() < 0.25 ? "invitee" : "owner";
		const providers = new Set();
		const projects = new Set();
		const sessions = new Set();
		let nextId = 1;

		const facts = () => ({
			role,
			providerIds: [...providers],
			projectIds: [...projects],
			sessionIds: [...sessions],
		});

		let state = model.createInitialFirstRunState(facts(), 1000);
		assert.deepEqual(model.checkFirstRunInvariants(state, facts()), []);

		for (let op = 0; op < OPS_PER_SEED; op += 1) {
			totalOps += 1;
			const action = Math.floor(rng() * 14);
			const now = 1000 + op;

			switch (action) {
				case 0:
					state = model.applyFirstRunEvent(state, { type: "START_TOUR" }, now);
					break;
				case 1: {
					const pid = `prov-${(nextId++ % 3) + 1}`;
					providers.add(pid);
					state = model.applyFirstRunEvent(state, { type: "SELECT_PROVIDER", providerId: pid, modelId: "m1" }, now);
					break;
				}
				case 2:
					state = model.applyFirstRunEvent(state, { type: "PROVIDER_OFFLINE", error: "offline" }, now);
					break;
				case 3:
					state = model.applyFirstRunEvent(state, { type: "RETRY_PROVIDER" }, now);
					break;
				case 4:
					state = model.applyFirstRunEvent(state, { type: rng() < 0.5 ? "POPUP_DENIED" : "CLEAR_POPUP_DENIED" }, now);
					break;
				case 5: {
					if (state.role === "owner" && state.selectedProviderId && providers.has(state.selectedProviderId)) {
						const projId = state.projectId ?? `proj-${nextId++}`;
						projects.add(projId);
						state = model.applyFirstRunEvent(state, { type: "CREATE_PROJECT", projectId: projId, projectName: "P" }, now);
					}
					break;
				}
				case 6: {
					if (state.role === "owner" && state.selectedProviderId && state.projectId && projects.has(state.projectId)) {
						const sessId = state.sessionId ?? `sess-${nextId++}`;
						sessions.add(sessId);
						state = model.applyFirstRunEvent(state, { type: "CREATE_SESSION", sessionId: sessId }, now);
					}
					break;
				}
				case 7:
					state = model.applyFirstRunEvent(state, { type: "SEND_FIRST_MESSAGE" }, now);
					break;
				case 8:
					state = model.applyFirstRunEvent(state, { type: "RECEIVE_REPLY" }, now);
					break;
				case 9:
					state = model.applyFirstRunEvent(state, { type: rng() < 0.5 ? "SKIP_TOUR" : "RESUME_TOUR" }, now);
					break;
				case 10: {
					if (providers.size > 0) {
						const gone = pick(rng, [...providers]);
						providers.delete(gone);
						state = model.applyFirstRunEvent(state, { type: "REMOVE_PROVIDER", providerId: gone }, now);
					}
					break;
				}
				case 11: {
					if (projects.size > 0) {
						const gone = pick(rng, [...projects]);
						projects.delete(gone);
						state = model.applyFirstRunEvent(state, { type: "REMOVE_PROJECT", projectId: gone }, now);
					}
					break;
				}
				case 12: {
					if (sessions.size > 0) {
						const gone = pick(rng, [...sessions]);
						sessions.delete(gone);
						state = model.applyFirstRunEvent(state, { type: "REMOVE_SESSION", sessionId: gone }, now);
					}
					break;
				}
				case 13: {
					const raw = model.serializeFirstRunState(state);
					const decoded = model.deserializeFirstRunState(raw);
					assert.equal(decoded.ok, true);
					role = rng() < 0.2 ? "invitee" : "owner";
					state = model.reconcileFirstRunState(decoded.state, facts(), now);
					break;
				}
			}

			state = model.reconcileFirstRunState(state, facts(), now);
			const violations = model.checkFirstRunInvariants(state, facts());
			assert.deepEqual(violations, [], `seed=${seed} op=${op} action=${action}: ${violations.join("; ")}`);
		}
	}

	assert.ok(totalOps >= 16000, `expected >= 16000 ops, ran ${totalOps}`);
});
