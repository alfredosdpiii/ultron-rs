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

const model = await import(pathToFileURL(path.join(WEB_ROOT, "src/first_run/model.ts")).href);
const router = await import(pathToFileURL(path.join(WEB_ROOT, "src/router/index.ts")).href);

function emptyFacts(role = "owner") {
	return { role, providerIds: [], projectIds: [], sessionIds: [] };
}

function runSteps(initialFacts, events) {
	let state = model.createInitialFirstRunState(initialFacts, 1000);
	for (let idx = 0; idx < events.length; idx += 1) {
		state = model.applyFirstRunEvent(state, events[idx], 1001 + idx);
	}
	return state;
}

test("zero providers configured stays on choose_provider and never crashes or advances", () => {
	const facts = emptyFacts("owner");
	const state = runSteps(facts, [
		{ type: "START_TOUR" },
		{ type: "CREATE_PROJECT", projectId: "p1", projectName: "Demo" },
	]);
	assert.equal(state.step, "choose_provider");
	assert.equal(state.projectId, null);
	assert.equal(state.zeroProviderHandled, true);
	assert.deepEqual(model.checkFirstRunInvariants(state, facts), []);
});

test("offline provider records error and retries without losing tour progress", () => {
	const offline = runSteps(emptyFacts("owner"), [
		{ type: "START_TOUR" },
		{ type: "PROVIDER_OFFLINE", error: "ECONNREFUSED" },
	]);
	assert.equal(offline.providerStatus, "offline");
	assert.equal(offline.providerError, "ECONNREFUSED");
	assert.equal(offline.step, "choose_provider");

	const retried = model.applyFirstRunEvent(offline, { type: "RETRY_PROVIDER" }, 1010);
	assert.equal(retried.providerStatus, "online");
	assert.equal(retried.providerError, null);
	assert.equal(retried.step, "choose_provider");
});

test("denied popup enables inline fallback without blocking walkthrough", () => {
	const denied = runSteps(emptyFacts("owner"), [{ type: "START_TOUR" }, { type: "POPUP_DENIED" }]);
	assert.equal(denied.popupDenied, true);

	const configured = model.applyFirstRunEvent(
		denied,
		{ type: "SELECT_PROVIDER", providerId: "local-stream", modelId: "fixture-model-a" },
		1011,
	);
	assert.equal(configured.popupDenied, false);
	assert.equal(configured.step, "create_project");
});

test("skipped step and return resumes cleanly without duplicating project or session", () => {
	const baseFacts = { role: "owner", providerIds: ["local-stream"], projectIds: [], sessionIds: [] };
	const paused = runSteps(baseFacts, [{ type: "SKIP_TOUR" }]);
	assert.equal(paused.step, "skipped");
	assert.equal(paused.resumeStep, "create_project");
	assert.equal(model.resolveLandingSurface(paused), "owner_home");

	const resumed = runSteps(baseFacts, [
		{ type: "SKIP_TOUR" },
		{ type: "RESUME_TOUR" },
		{ type: "CREATE_PROJECT", projectId: "proj-1", projectName: "Starter" },
		{ type: "CREATE_PROJECT", projectId: "proj-2", projectName: "Dup" },
		{ type: "CREATE_SESSION", sessionId: "sess-1" },
		{ type: "CREATE_SESSION", sessionId: "sess-2" },
	]);
	assert.equal(resumed.projectId, "proj-1");
	assert.equal(resumed.projectCreateCount, 1);
	assert.equal(resumed.sessionId, "sess-1");
	assert.equal(resumed.sessionCreateCount, 1);
	assert.deepEqual(
		model.checkFirstRunInvariants(resumed, { ...baseFacts, projectIds: ["proj-1"], sessionIds: ["sess-1"] }),
		[],
	);
});

test("returning owner with existing project routes directly to owner_home", () => {
	const facts = { role: "owner", providerIds: ["local-stream"], projectIds: ["proj-existing"], sessionIds: ["sess-existing"] };
	const state = model.createInitialFirstRunState(facts, 2000);
	assert.equal(state.step, "complete");
	assert.equal(model.resolveLandingSurface(state), "owner_home");
	assert.deepEqual(model.checkFirstRunInvariants(state, facts), []);
});

test("invite-only profile never sees owner tour even on events or persisted owner state", () => {
	const inviteeFacts = emptyFacts("invitee");
	const afterStart = runSteps(inviteeFacts, [{ type: "START_TOUR" }]);
	assert.equal(afterStart.step, "skipped");
	assert.equal(model.resolveLandingSurface(afterStart), "invitee_home");

	const ownerState = model.createInitialFirstRunState(emptyFacts("owner"), 3002);
	const reconciled = model.reconcileFirstRunState(ownerState, inviteeFacts, 3003);
	assert.equal(reconciled.role, "invitee");
	assert.equal(reconciled.step, "skipped");
	assert.equal(model.resolveLandingSurface(reconciled), "invitee_home");
	assert.deepEqual(model.checkFirstRunInvariants(reconciled, inviteeFacts), []);
});

test("removal during tour detects stale provider, project, or session and rewinds cleanly", () => {
	const fullFacts = { role: "owner", providerIds: ["p1"], projectIds: ["proj-1"], sessionIds: ["sess-1"] };
	const state = runSteps(emptyFacts("owner"), [
		{ type: "START_TOUR" },
		{ type: "SELECT_PROVIDER", providerId: "p1" },
		{ type: "CREATE_PROJECT", projectId: "proj-1", projectName: "Alpha" },
		{ type: "CREATE_SESSION", sessionId: "sess-1" },
	]);
	assert.deepEqual(model.checkFirstRunInvariants(state, fullFacts), []);

	const noProjFacts = { ...fullFacts, projectIds: [] };
	const afterProjectRemoved = model.reconcileFirstRunState(state, noProjFacts, 4005);
	assert.equal(afterProjectRemoved.projectId, null);
	assert.equal(afterProjectRemoved.step, "create_project");
	assert.ok(afterProjectRemoved.staleNotice?.includes("Tour project was removed."));
	assert.deepEqual(model.checkFirstRunInvariants(afterProjectRemoved, noProjFacts), []);

	const noProvFacts = { ...noProjFacts, providerIds: [] };
	const afterProviderRemoved = model.reconcileFirstRunState(afterProjectRemoved, noProvFacts, 4006);
	assert.equal(afterProviderRemoved.selectedProviderId, null);
	assert.equal(afterProviderRemoved.step, "choose_provider");
	assert.ok(afterProviderRemoved.staleNotice?.includes("Selected provider was removed."));
	assert.deepEqual(model.checkFirstRunInvariants(afterProviderRemoved, noProvFacts), []);
});

test("refresh and unfinished onboarding round-trip through serialization cleanly", () => {
	const facts = { role: "owner", providerIds: ["local-stream"], projectIds: [], sessionIds: [] };
	const state = runSteps(emptyFacts("owner"), [
		{ type: "START_TOUR" },
		{ type: "SELECT_PROVIDER", providerId: "local-stream", modelId: "fixture-model-a" },
	]);
	const decoded = model.deserializeFirstRunState(model.serializeFirstRunState(state));
	assert.equal(decoded.ok, true);
	if (decoded.ok) {
		const resumed = model.reconcileFirstRunState(decoded.state, facts, 5003);
		assert.equal(resumed.step, "create_project");
		assert.equal(resumed.selectedProviderId, "local-stream");
		assert.deepEqual(model.checkFirstRunInvariants(resumed, facts), []);
	}
});

test("home tile builder scales cleanly to 40+ installed apps and /onboarding is a known route", () => {
	const { appTiles, projectTiles } = model.buildHomeTiles([], [], 40);
	assert.equal(appTiles.length, 40);
	assert.equal(projectTiles.length, 0);

	const onboardingScope = router.parseRouteScope("/onboarding", 1);
	assert.equal(router.isKnownRoute(onboardingScope), true);
	assert.equal(onboardingScope.kind, "home");
});
