import assert from "node:assert/strict";
import test from "node:test";
import { HOST_PACKAGES, hostDependencyIn, isHostPackage } from "../src/node/host-packages.ts";
import { installDualNameResolverHook, resolveDualNameSpecifier, UnsupportedModuleError } from "../src/node/resolver.ts";
import { scaffoldThirdPartyPluginFiles } from "../src/template/scaffold.ts";

const hook = installDualNameResolverHook();
test.after(() => hook.deregister());

test("dual-name resolver maps both @earendil-works/pi-roam/v1* and @ultron/roam/v1* identically", async () => {
	const subpaths = ["v1", "v1/server", "v1/worker", "v1/web", "v1/web/kit", "v1/testing", "v1/testing/register", "v1/testing/component"];
	for (const sub of subpaths) {
		const a = resolveDualNameSpecifier(`@earendil-works/pi-roam/${sub}`);
		const b = resolveDualNameSpecifier(`@ultron/roam/${sub}`);
		assert.equal(a, b, `resolver mismatch for ${sub}`);
	}

	const eReg = await import("@earendil-works/pi-roam/v1/testing/register");
	const uReg = await import("@ultron/roam/v1/testing/register");
	assert.equal(eReg.createRegisterFixture, uReg.createRegisterFixture);

	const eComp = await import("@earendil-works/pi-roam/v1/testing/component");
	const uComp = await import("@ultron/roam/v1/testing/component");
	assert.equal(eComp.createComponentFixture, uComp.createComponentFixture);
});

test("unsupported module subpaths fail with unsupported-module diagnostic", () => {
	for (const bad of ["@earendil-works/pi-roam", "@ultron/roam", "@earendil-works/pi-roam/internal", "@ultron/roam/v2"]) {
		assert.throws(
			() => resolveDualNameSpecifier(bad),
			(err) => err instanceof UnsupportedModuleError && err.code === "unsupported-module",
		);
	}
});

test("HOST_PACKAGES rejects host peers in dependencies or optionalDependencies", () => {
	for (const pkg of ["@earendil-works/pi-roam", "@ultron/roam", "react", "react-dom", "@base-ui/react", "marked"]) {
		assert.equal(HOST_PACKAGES.has(pkg), true, `missing ${pkg} in HOST_PACKAGES`);
		assert.equal(isHostPackage(pkg), true);
		assert.deepEqual(hostDependencyIn({ dependencies: { [pkg]: "1.0.0" } }), { field: "dependencies", name: pkg });
		assert.deepEqual(hostDependencyIn({ optionalDependencies: { [pkg]: "1.0.0" } }), {
			field: "optionalDependencies",
			name: pkg,
		});
	}
	assert.equal(isHostPackage("@earendil-works/elanor-ui"), true);
	assert.equal(
		hostDependencyIn({
			peerDependencies: { "@earendil-works/pi-roam": "=1.0.2", react: "=19.1.0" },
			dependencies: { "tiny-helper": "=1.0.0" },
		}),
		undefined,
	);
});

test("testing/register & testing/component enforce reserved pi.*, registration order, reentrancy, cancellation, non-serializable, disposal", async () => {
	const { createRegisterFixture, BridgeRefusalError } = await import("@earendil-works/pi-roam/v1/testing/register");
	const { createComponentFixture } = await import("@ultron/roam/v1/testing/component");

	assert.throws(
		() => createRegisterFixture("pi.secret"),
		(err) => err instanceof BridgeRefusalError && err.code === "reserved-namespace",
	);

	const asyncFixture = createRegisterFixture("acme.async");
	assert.throws(
		() => asyncFixture.register(async () => {}),
		(err) => err instanceof BridgeRefusalError && err.code === "registration-order",
	);

	const fixture = createRegisterFixture("acme.counter", { count: 0 });
	let leakedApi;
	fixture.register((api) => {
		leakedApi = api;
		api.registerAction("inc", async (payload, ctx) => {
			if (payload?.reenter) {
				await fixture.invokeAction("inc", { delta: 1 });
			}
			const next = Number(ctx.read("count") ?? 0) + Number(payload?.delta ?? 1);
			ctx.call("set", { key: "count", value: next });
			return { count: next };
		});
		api.registerOffer("summarize", (payload) => ({ label: `count=${payload.count}` }));
	});

	assert.throws(
		() => leakedApi.registerAction("late", () => null),
		(err) => err instanceof BridgeRefusalError && err.code === "registration-order",
	);

	assert.throws(
		() => leakedApi.resolveModule("@earendil-works/pi-roam/v99"),
		(err) => err instanceof BridgeRefusalError && err.code === "unsupported-module",
	);

	const comp = createComponentFixture(fixture, (state, rev) => `<p data-rev="${rev}">${state.count}</p>`);
	const snap = await comp.triggerAction("inc", { delta: 2 });
	assert.equal(snap.revision, 1);
	assert.equal(snap.html, '<p data-rev="1">2</p>');

	const offerRes = await comp.invokeOffer("summarize", { count: 2 });
	assert.deepEqual(offerRes.result, { label: "count=2" });
	assert.equal(offerRes.revision, 1);

	await assert.rejects(
		() => fixture.invokeAction("inc", { reenter: true }),
		(err) => err instanceof BridgeRefusalError && err.code === "reentrant",
	);

	const cyclic = {};
	cyclic.self = cyclic;
	await assert.rejects(
		() => fixture.invokeAction("inc", cyclic),
		(err) => err instanceof BridgeRefusalError && err.code === "non-serializable",
	);
	await assert.rejects(
		() => fixture.invokeAction("inc", { bad: BigInt(1) }),
		(err) => err instanceof BridgeRefusalError && err.code === "non-serializable",
	);

	const ctl = new AbortController();
	ctl.abort();
	await assert.rejects(
		() => fixture.invokeAction("inc", { delta: 5 }, { signal: ctl.signal }),
		(err) => err instanceof BridgeRefusalError && err.code === "cancelled",
	);
	assert.equal(fixture.state.get("count"), 2);

	fixture.dispose();
	await assert.rejects(
		() => fixture.invokeAction("inc", { delta: 1 }),
		(err) => err instanceof BridgeRefusalError && err.code === "disposed",
	);
});

test("scaffold template produces release-pinned plugin without host dependencies", () => {
	const files = scaffoldThirdPartyPluginFiles({ name: "acme.tally", title: "Tally" });
	const pkg = JSON.parse(files["package.json"]);
	assert.equal(hostDependencyIn(pkg), undefined);
	assert.equal(pkg.peerDependencies["@earendil-works/pi-roam"], "=1.0.2");
	const manifest = JSON.parse(files["plugin.json"]);
	assert.equal(manifest.name, "acme.tally");
});
