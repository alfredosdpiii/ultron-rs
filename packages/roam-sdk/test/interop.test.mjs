import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const SDK_ROOT = path.resolve(TEST_DIR, "..");
const REPO_ROOT = path.resolve(SDK_ROOT, "../..");
const ULTRON_PKG = JSON.parse(readFileSync(path.join(SDK_ROOT, "package.json"), "utf8"));
const COMPAT_DIR = path.join(SDK_ROOT, "compat/earendil-pi-roam");
const COMPAT_PKG = JSON.parse(readFileSync(path.join(COMPAT_DIR, "package.json"), "utf8"));

function resolveFromExports(specifier, pkgName, pkgJson, baseDir) {
	if (!specifier.startsWith(`${pkgName}/`)) return undefined;
	const subpath = `./${specifier.slice(pkgName.length + 1)}`;
	const entry = pkgJson.exports?.[subpath];
	if (!entry) return undefined;
	const rel = typeof entry === "string" ? entry : entry.import;
	return rel ? pathToFileURL(path.resolve(baseDir, rel)).href : undefined;
}

registerHooks({
	resolve(specifier, context, nextResolve) {
		const hit =
			resolveFromExports(specifier, "@ultron/roam", ULTRON_PKG, SDK_ROOT) ??
			resolveFromExports(specifier, "@earendil-works/pi-roam", COMPAT_PKG, COMPAT_DIR);
		if (hit) return { url: hit, shortCircuit: true };
		return nextResolve(specifier, context);
	},
});

function locateRustBinary() {
	const candidates = [
		path.join(REPO_ROOT, "target/release/roam-wire-codec"),
		path.join(REPO_ROOT, "target/debug/roam-wire-codec"),
	];
	for (const p of candidates) {
		if (existsSync(p)) return p;
	}
	const built = spawnSync("cargo", ["build", "-p", "ultron-roam-core", "--bin", "roam-wire-codec"], {
		cwd: REPO_ROOT,
		encoding: "utf8",
	});
	assert.equal(built.status, 0, `cargo build roam-wire-codec failed:\n${built.stderr}`);
	return path.join(REPO_ROOT, "target/debug/roam-wire-codec");
}

function runRustCodec(bin, cmd, input) {
	const res = spawnSync(bin, [cmd, input], { cwd: REPO_ROOT, encoding: "utf8" });
	return {
		status: res.status,
		stdout: res.stdout.trim() ? JSON.parse(res.stdout) : null,
		stderr: res.stderr.trim() ? JSON.parse(res.stderr) : null,
	};
}

const ALL_SUBPATHS = [
	"v1",
	"v1/server",
	"v1/worker",
	"v1/web",
	"v1/web/kit",
	"v1/testing",
	"v1/testing/component",
	"v1/testing/register",
];

test("every supported v1 subpath imports cleanly under both @earendil-works/pi-roam and @ultron/roam", async () => {
	for (const sub of ALL_SUBPATHS) {
		const eMod = await import(`@earendil-works/pi-roam/${sub}`);
		const uMod = await import(`@ultron/roam/${sub}`);
		assert.equal(eMod.SUBPATH, `./${sub}`);
		assert.equal(uMod.SUBPATH, `./${sub}`);
		assert.deepEqual(Object.keys(eMod).sort(), Object.keys(uMod).sort());
	}
});

test("v1 export inventory covers all upstream d5c6ac06 subpaths and never stubs deferred symbols", async () => {
	const v1 = await import("@ultron/roam/v1");
	const inv = v1.V1_EXPORT_INVENTORY;
	assert.equal(inv.schema_version, 1);
	assert.equal(inv.subpaths.length, 8);
	assert.ok(inv.plugin_contract_subpaths.length >= 80);
	assert.ok(inv.summary.frozen_exports > 0);
	assert.ok(inv.summary.deferred_exports > 0);
	assert.equal(v1.isExportFrozen("./v1", "PROTOCOL_VERSION"), true);
	const deferredEntry = inv.subpaths[0].exports.find((e) => e.status === "deferred" && e.kind === "value");
	assert.ok(deferredEntry, "expected at least one deferred value symbol in ./v1");
	assert.equal(Object.hasOwn(v1, deferredEntry.name), false, `deferred symbol ${deferredEntry.name} must not be stubbed`);
});

test("all 27 Gate B Chord v6 vectors round-trip byte-for-byte identically across TS and Rust roam-wire-codec", async () => {
	const { decodeFrame, decodeHex, encodeFrame, encodeHex, openPartJson, validateSegmentRefs } = await import(
		"@earendil-works/pi-roam/v1"
	);
	const rustBin = locateRustBinary();
	const fixturePath = path.join(REPO_ROOT, "crates/roam-core/testdata/wire/gate_b_chord_v6_vectors.json");
	const doc = JSON.parse(readFileSync(fixturePath, "utf8"));
	const vectors = doc.chord_wire_v6.vectors;
	assert.equal(vectors.length, 27);

	for (const vec of vectors) {
		const bytes = decodeHex(vec.hex);
		const tsFrame = decodeFrame(bytes);
		const tsReencoded = encodeHex(encodeFrame(tsFrame));
		assert.equal(tsReencoded, vec.hex, `TS byte-exact mismatch on ${vec.name}`);
		assert.equal(tsFrame.message.kind, vec.kind);

		const rustRes = runRustCodec(rustBin, "decode-hex", vec.hex);
		assert.equal(rustRes.status, 0, `Rust failed on ${vec.name}: ${JSON.stringify(rustRes.stderr)}`);
		assert.equal(rustRes.stdout.ok, true);
		assert.equal(rustRes.stdout.roundtrip_exact, true);
		assert.equal(rustRes.stdout.hex, tsReencoded, `Rust vs TS hex mismatch on ${vec.name}`);
		assert.equal(rustRes.stdout.frame.message.kind, tsFrame.message.kind);

		if (vec.name === "bound_with_deflated_part") {
			const opened = openPartJson(tsFrame.message.holds[0].members[1].value);
			assert.equal(typeof opened, "object");
		}
		if (tsFrame.message.kind === "call" && tsFrame.message.args && tsFrame.message.segments) {
			validateSegmentRefs(openPartJson(tsFrame.message.args), tsFrame.message.segments.length);
		}
		if (tsFrame.message.kind === "result" && tsFrame.message.value && tsFrame.message.segments) {
			validateSegmentRefs(openPartJson(tsFrame.message.value), tsFrame.message.segments.length);
		}
	}
});

test("corrupt and unsupported-version frames return identical structured WireCodecError in TS and Rust", async () => {
	const { decodeFrame, decodeHex, WireCodecError } = await import("@ultron/roam/v1");
	const rustBin = locateRustBinary();
	const corruptCases = [
		{ name: "hello_v5", hex: "00050194b45c7e207000800000000000000100" },
		{ name: "hello_v7", hex: "00070194b45c7e207000800000000000000100" },
		{ name: "unknown_kind", hex: "1f" },
		{ name: "invalid_old_flag", hex: "2f" },
		{ name: "trailing_garbage", hex: "0f00" },
		{ name: "origin_on_ping", hex: "8f01" },
		{ name: "closed_no_origin", hex: "0e" },
		{ name: "retry_zero_hops", hex: "0b0100" },
		{ name: "overlong_varint", hex: "02808080808080808001" },
	];

	for (const tc of corruptCases) {
		let tsErr;
		try {
			decodeFrame(decodeHex(tc.hex));
		} catch (err) {
			tsErr = err;
		}
		assert.ok(tsErr instanceof WireCodecError, `TS must throw WireCodecError on ${tc.name}`);
		const rustRes = runRustCodec(rustBin, "decode-hex", tc.hex);
		assert.equal(rustRes.status, 1, `Rust must reject ${tc.name}`);
		const rErr = rustRes.stderr.error;
		assert.equal(tsErr.code, rErr.code, `code mismatch on ${tc.name}`);
		assert.equal(tsErr.reason ?? undefined, rErr.reason ?? undefined, `reason mismatch on ${tc.name}`);
		assert.equal(tsErr.kind, rErr.kind, `kind mismatch on ${tc.name}`);
	}
});

test("BridgeCall valid and invalid messages match byte-for-byte and error-for-error across TS and Rust", async () => {
	const { parseBridgeMessage } = await import("@earendil-works/pi-roam/v1/web");
	const { WireCodecError } = await import("@ultron/roam/v1");
	const rustBin = locateRustBinary();
	const fixturePath = path.join(REPO_ROOT, "crates/roam-core/testdata/wire/bridge_messages.json");
	const fixture = JSON.parse(readFileSync(fixturePath, "utf8"));

	for (const vc of fixture.valid) {
		const tsMsg = parseBridgeMessage(vc.input);
		const rustRes = runRustCodec(rustBin, "validate-bridge", JSON.stringify(vc.input));
		assert.equal(rustRes.status, 0, `Rust rejected valid bridge case ${vc.name}: ${JSON.stringify(rustRes.stderr)}`);
		assert.deepEqual(tsMsg, rustRes.stdout.message, `TS vs Rust bridge mismatch on ${vc.name}`);
	}

	for (const ic of fixture.invalid) {
		let tsErr;
		try {
			parseBridgeMessage(ic.input);
		} catch (err) {
			tsErr = err;
		}
		assert.ok(tsErr instanceof WireCodecError, `TS must reject invalid bridge case ${ic.name}`);
		const rustRes = runRustCodec(rustBin, "validate-bridge", JSON.stringify(ic.input));
		assert.equal(rustRes.status, 1, `Rust must reject invalid bridge case ${ic.name}`);
		assert.equal(tsErr.code, rustRes.stderr.error.code, `bridge error code mismatch on ${ic.name}`);
		assert.equal(tsErr.reason, rustRes.stderr.error.reason, `bridge error reason mismatch on ${ic.name}`);
		assert.equal(tsErr.kind, rustRes.stderr.error.kind, `bridge error kind mismatch on ${ic.name}`);
	}
});
