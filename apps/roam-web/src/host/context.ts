import {
	createHostBridgeClient,
	defaultPhoneRailOverride,
	defaultSignInState,
	type HostBridgeClient,
	type HostBridgeSnapshot,
} from "@ultron/roam/host";
import { createContext, useContext } from "react";

export type HostBridgeContextValue = {
	readonly client: HostBridgeClient;
	readonly snapshot: HostBridgeSnapshot;
};

const STANDALONE_SNAPSHOT: HostBridgeSnapshot = {
	mode: "standalone",
	hostKind: "standalone",
	boundOrigin: null,
	sessionId: null,
	handshakeSeq: 0,
	capabilities: [],
	signIn: defaultSignInState(),
	phoneRail: defaultPhoneRailOverride(),
	lastRoute: "/",
	rejectedSpoofedCount: 0,
	ignoredUnknownCount: 0,
	rpcCompletedCount: 0,
	lastError: null,
};

const fallbackClient = createHostBridgeClient({ standalone: true });

export const HostBridgeContext = createContext<HostBridgeContextValue>({
	client: fallbackClient,
	snapshot: STANDALONE_SNAPSHOT,
});

export function useHostBridge(): HostBridgeContextValue {
	return useContext(HostBridgeContext);
}
