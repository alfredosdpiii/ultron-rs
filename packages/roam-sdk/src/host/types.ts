export const HOST_BRIDGE_CHANNEL = "pi.host-bridge.v1" as const;
export const HOST_BRIDGE_VERSION = 1 as const;

export type HostShellKind = "desktop-mac" | "radius-webview" | "standalone";
export type ConnectedHostShellKind = Exclude<HostShellKind, "standalone">;

export const ALL_HOST_CAPABILITIES = [
	"hostSignIn",
	"navigationHandoff",
	"phoneRailOverride",
	"externalOpen",
	"clipboard",
] as const;

export type HostCapability = (typeof ALL_HOST_CAPABILITIES)[number];

export type HostBridgeMode = "standalone" | "handshaking" | "connected" | "disconnected";

export type HostHandshake = {
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly sessionId: string;
	readonly hostKind: ConnectedHostShellKind;
	readonly origin: string;
	readonly capabilities: readonly HostCapability[];
	readonly seq: number;
};

export type HostSignInCustody = "host" | "page";

export type HostSignInState = {
	readonly custody: HostSignInCustody;
	readonly authenticated: boolean;
	readonly hostKind: HostShellKind;
	readonly accountId: string | null;
	readonly sessionId: string | null;
	readonly revokedReason: string | null;
	readonly revision: number;
};

export type PhoneRailItemOverride = {
	readonly id: string;
	readonly label: string;
	readonly href: string;
};

export type PhoneRailOverride = {
	readonly active: boolean;
	readonly hidden: boolean;
	readonly reserveLeadingPx: number;
	readonly reserveTrailingPx: number;
	readonly safeAreaBottomPx: number;
	readonly customItems: readonly PhoneRailItemOverride[] | null;
	readonly revision: number;
};

export type PhoneRailOverrideInput = {
	readonly hidden?: boolean;
	readonly reserveLeadingPx?: number;
	readonly reserveTrailingPx?: number;
	readonly safeAreaBottomPx?: number;
	readonly customItems?: readonly PhoneRailItemOverride[] | null;
};

export type NavigationHandoffTarget = "in-place" | "new-window" | "external";

export type NavigationHandoffRequest = {
	readonly href: string;
	readonly target?: NavigationHandoffTarget;
	readonly replace?: boolean;
};

export type NavigationHandoffResult = {
	readonly handled: boolean;
	readonly fallback: "router" | "none";
	readonly resolvedHref: string;
	readonly reason?: string;
};

export type HostHelloMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:hello";
	readonly sessionId: string;
	readonly hostKind: ConnectedHostShellKind;
	readonly capabilities: readonly HostCapability[];
	readonly seq: number;
};

export type HostCapsMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:caps";
	readonly sessionId: string;
	readonly capabilities: readonly HostCapability[];
	readonly seq: number;
};

export type HostSignInMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:signIn";
	readonly sessionId: string;
	readonly accountId: string;
};

export type HostSignOutMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:signOut";
	readonly sessionId: string;
	readonly reason?: string;
};

export type HostRevokeMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:revoke";
	readonly sessionId: string;
	readonly reason: string;
};

export type HostPhoneRailMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:phoneRail";
	readonly sessionId: string;
	readonly override: PhoneRailOverrideInput | null;
};

export type HostNavigateMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:navigate";
	readonly sessionId: string;
	readonly href: string;
	readonly replace?: boolean;
};

export type HostRpcResponseMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:rpcResponse";
	readonly sessionId: string;
	readonly rpcId: string;
	readonly ok: boolean;
	readonly result?: unknown;
	readonly error?: string;
};

export type HostDisconnectMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "host:disconnect";
	readonly sessionId: string;
	readonly reason?: string;
};

export type PageReadyMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "page:ready";
	readonly sessionId: string;
	readonly seq: number;
	readonly route: string;
};

export type PageByeMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "page:bye";
	readonly sessionId: string | null;
};

export type PageRouteMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "page:route";
	readonly sessionId: string;
	readonly href: string;
};

export type PageSignedOutMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "page:signedOut";
	readonly sessionId: string | null;
};

export type PageRpcRequestMessage = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly type: "page:rpcRequest";
	readonly sessionId: string;
	readonly rpcId: string;
	readonly method: string;
	readonly params?: unknown;
};

export type HostToPageMessage =
	| HostHelloMessage
	| HostCapsMessage
	| HostSignInMessage
	| HostSignOutMessage
	| HostRevokeMessage
	| HostPhoneRailMessage
	| HostNavigateMessage
	| HostRpcResponseMessage
	| HostDisconnectMessage;

export type PageToHostMessage =
	| PageReadyMessage
	| PageByeMessage
	| PageRouteMessage
	| PageSignedOutMessage
	| PageRpcRequestMessage;

export type HostBridgeMessage = HostToPageMessage | PageToHostMessage;

export type HostBridgeSnapshot = {
	readonly mode: HostBridgeMode;
	readonly hostKind: HostShellKind;
	readonly boundOrigin: string | null;
	readonly sessionId: string | null;
	readonly handshakeSeq: number;
	readonly capabilities: readonly HostCapability[];
	readonly signIn: HostSignInState;
	readonly phoneRail: PhoneRailOverride;
	readonly lastRoute: string;
	readonly rejectedSpoofedCount: number;
	readonly ignoredUnknownCount: number;
	readonly rpcCompletedCount: number;
	readonly lastError: string | null;
};

export type HostMessageSourceLike = object;

export type HostIncomingEvent = {
	readonly data: unknown;
	readonly origin: string;
	readonly source: HostMessageSourceLike | null;
};

export type HostTransport = {
	readonly postMessage: (message: PageToHostMessage, targetOrigin: string) => void;
	readonly subscribe: (listener: (event: HostIncomingEvent) => void) => () => void;
	readonly expectedSource: HostMessageSourceLike | null;
	readonly initialOrigin?: string | null;
};

export type HostBridgeClientOptions = {
	readonly transport?: HostTransport | null;
	readonly expectedOrigin?: string | null;
	readonly standalone?: boolean;
	readonly initialRoute?: string;
	readonly rpcTimeoutMs?: number;
	readonly onSignInChange?: (state: HostSignInState) => void;
	readonly onRevoke?: (reason: string, previousAccountId: string | null) => void;
	readonly onHostNavigate?: (href: string, replace: boolean) => void;
	readonly onPhoneRailChange?: (override: PhoneRailOverride) => void;
};
