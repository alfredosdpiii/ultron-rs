import * as eV1 from "@earendil-works/pi-roam/v1";
import * as eServer from "@earendil-works/pi-roam/v1/server";
import * as eWorker from "@earendil-works/pi-roam/v1/worker";
import * as eWeb from "@earendil-works/pi-roam/v1/web";
import * as eWebKit from "@earendil-works/pi-roam/v1/web/kit";
import * as eTesting from "@earendil-works/pi-roam/v1/testing";
import * as eTestingComponent from "@earendil-works/pi-roam/v1/testing/component";
import * as eTestingRegister from "@earendil-works/pi-roam/v1/testing/register";

import * as uV1 from "@ultron/roam/v1";
import * as uServer from "@ultron/roam/v1/server";
import * as uWorker from "@ultron/roam/v1/worker";
import * as uWeb from "@ultron/roam/v1/web";
import * as uWebKit from "@ultron/roam/v1/web/kit";
import * as uTesting from "@ultron/roam/v1/testing";
import * as uTestingComponent from "@ultron/roam/v1/testing/component";
import * as uTestingRegister from "@ultron/roam/v1/testing/register";

const helloFrame: eV1.ChordFrame = {
	message: {
		kind: "hello",
		protocol: uV1.PROTOCOL_VERSION,
		incarnation: "0194b45c-7e20-7000-8000-000000000001",
		calls: 16,
	},
};

const encoded: Uint8Array = eWorker.encodeFrame(helloFrame);
const decoded: uWorker.ChordFrame = uWorker.decodeFrame(encoded);
void decoded;

const bridge: eWeb.BridgeCall = uWebKit.parseBridgeMessage({
	channel: eWeb.BRIDGE_CHANNEL,
	kind: "ready",
});
void bridge;

const manifest: eV1.PluginManifest = {
	name: "acme.tally",
	version: "1.0.0",
	title: "Tally",
	description: "Counter example",
	icon: null,
	requires: [],
	default: "on",
};

const storeCfg: eServer.ChordStoreConfig = {
	journal_mode: "WAL",
	synchronous: "NORMAL",
	wal_autocheckpoint: 1000,
	schema_version: uServer.CHORD_SQLITE_SCHEMA_VERSION,
	migration_chunk_size: eServer.CHORD_MIGRATION_CHUNK_SIZE,
	checkpoint_truncate_on_close: true,
};

const subpaths = [
	eV1.SUBPATH,
	eServer.SUBPATH,
	eWorker.SUBPATH,
	eWeb.SUBPATH,
	eWebKit.SUBPATH,
	eTesting.SUBPATH,
	eTestingComponent.SUBPATH,
	eTestingRegister.SUBPATH,
	uV1.SUBPATH,
	uServer.SUBPATH,
	uWorker.SUBPATH,
	uWeb.SUBPATH,
	uWebKit.SUBPATH,
	uTesting.SUBPATH,
	uTestingComponent.SUBPATH,
	uTestingRegister.SUBPATH,
];

const _check: [
	eV1.PluginManifest,
	uServer.ChordStoreConfig,
	readonly string[],
	typeof eTesting.V1_EXPORT_INVENTORY,
	typeof uTestingComponent.BRIDGE_CHANNEL,
	typeof uTestingRegister.isExportFrozen,
] = [
	manifest,
	storeCfg,
	subpaths,
	eTesting.V1_EXPORT_INVENTORY,
	uTestingComponent.BRIDGE_CHANNEL,
	uTestingRegister.isExportFrozen,
];
void _check;

const webMeta: eWeb.BaseBundleMeta = {
	baseHash: "abc123",
	pluginBundleHash: "def456",
	generation: 1,
};
const webScope: uWeb.RouteScope = {
	kind: "workspace",
	workspaceId: "alpha",
	path: "/fixture/alpha",
	generation: 1,
};
const webMessages = eWeb.defineMessages("pi.test", { en: { hello: "Hello {name}" } });
const webHostIds: readonly uWebKit.HostPackageId[] = uWeb.WEB_HOST_PACKAGE_IDS;
const webErr: eWeb.ErrorReport = uWeb.createErrorReport("test", new Error("boom"));
void [webMeta, webScope, webMessages, webHostIds, webErr];
