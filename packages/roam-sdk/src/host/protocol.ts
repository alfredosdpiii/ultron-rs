import {
	ALL_HOST_CAPABILITIES,
	HOST_BRIDGE_CHANNEL,
	HOST_BRIDGE_VERSION,
	type ConnectedHostShellKind,
	type HostCapability,
	type HostSignInState,
	type HostToPageMessage,
	type PhoneRailItemOverride,
	type PhoneRailOverride,
	type PhoneRailOverrideInput,
} from "./types.ts";

const CAPABILITY_SET = new Set<string>(ALL_HOST_CAPABILITIES);
const HOST_KIND_SET = new Set<string>(["desktop-mac", "radius-webview"]);

function isPlainObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isHostCapability(value: unknown): value is HostCapability {
	return typeof value === "string" && CAPABILITY_SET.has(value);
}

export function isConnectedHostShellKind(value: unknown): value is ConnectedHostShellKind {
	return typeof value === "string" && HOST_KIND_SET.has(value);
}

export function sanitizeCapabilities(raw: unknown): readonly HostCapability[] | null {
	if (!Array.isArray(raw)) return null;
	const seen = new Set<HostCapability>();
	for (const item of raw) {
		if (typeof item !== "string") return null;
		if (isHostCapability(item)) seen.add(item);
	}
	return ALL_HOST_CAPABILITIES.filter((cap) => seen.has(cap));
}

export function mergeCapabilitiesMonotonic(
	current: readonly HostCapability[],
	incoming: readonly HostCapability[],
): readonly HostCapability[] {
	const merged = new Set<HostCapability>(current);
	for (const cap of incoming) merged.add(cap);
	return ALL_HOST_CAPABILITIES.filter((cap) => merged.has(cap));
}

export function normalizeOrigin(raw: string | null | undefined): string | null {
	if (typeof raw !== "string") return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed === "null" || trimmed === "*" || !URL.canParse(trimmed)) return null;
	const parsed = new URL(trimmed);
	if (parsed.protocol !== "http:" && parsed.protocol !== "https:" && parsed.protocol !== "app:") {
		return null;
	}
	return parsed.origin === "null" ? `${parsed.protocol}//${parsed.host}` : parsed.origin;
}

function isNonEmptyString(value: unknown, maxLen = 512): value is string {
	return typeof value === "string" && value.length > 0 && value.length <= maxLen;
}

function isPositiveInt(value: unknown): value is number {
	return typeof value === "number" && Number.isInteger(value) && value >= 1;
}

function clampPx(value: unknown, max = 512): number {
	if (typeof value !== "number" || !Number.isFinite(value)) return 0;
	return Math.max(0, Math.min(max, Math.round(value)));
}

function sanitizePhoneRailItems(raw: unknown): readonly PhoneRailItemOverride[] | null {
	if (raw === null || raw === undefined) return null;
	if (!Array.isArray(raw) || raw.length > 16) return null;
	const items: PhoneRailItemOverride[] = [];
	for (const entry of raw) {
		if (!isPlainObject(entry)) return null;
		if (!isNonEmptyString(entry.id, 64) || !isNonEmptyString(entry.label, 64)) return null;
		if (!isNonEmptyString(entry.href, 256) || !entry.href.startsWith("/")) return null;
		items.push({ id: entry.id, label: entry.label, href: entry.href });
	}
	return items;
}

export function defaultSignInState(): HostSignInState {
	return {
		custody: "page",
		authenticated: false,
		hostKind: "standalone",
		accountId: null,
		sessionId: null,
		revokedReason: null,
		revision: 0,
	};
}

export function defaultPhoneRailOverride(revision = 0): PhoneRailOverride {
	return {
		active: false,
		hidden: false,
		reserveLeadingPx: 0,
		reserveTrailingPx: 0,
		safeAreaBottomPx: 0,
		customItems: null,
		revision,
	};
}

export function normalizePhoneRailOverride(
	input: PhoneRailOverrideInput | null,
	revision: number,
): PhoneRailOverride {
	if (input === null) return defaultPhoneRailOverride(revision);
	return {
		active: true,
		hidden: Boolean(input.hidden),
		reserveLeadingPx: clampPx(input.reserveLeadingPx),
		reserveTrailingPx: clampPx(input.reserveTrailingPx),
		safeAreaBottomPx: clampPx(input.safeAreaBottomPx),
		customItems: sanitizePhoneRailItems(input.customItems),
		revision,
	};
}

type MessageEnvelope = {
	readonly channel: typeof HOST_BRIDGE_CHANNEL;
	readonly version: typeof HOST_BRIDGE_VERSION;
	readonly sessionId: string;
};

type MessageParser = (raw: Record<string, unknown>, env: MessageEnvelope) => HostToPageMessage | null;

const HOST_MESSAGE_PARSERS: Readonly<Record<string, MessageParser>> = {
	"host:hello": (raw, env) => {
		if (!isConnectedHostShellKind(raw.hostKind) || !isPositiveInt(raw.seq)) return null;
		const capabilities = sanitizeCapabilities(raw.capabilities);
		if (!capabilities) return null;
		return { ...env, type: "host:hello", hostKind: raw.hostKind, capabilities, seq: raw.seq };
	},
	"host:caps": (raw, env) => {
		if (!isPositiveInt(raw.seq)) return null;
		const capabilities = sanitizeCapabilities(raw.capabilities);
		if (!capabilities) return null;
		return { ...env, type: "host:caps", capabilities, seq: raw.seq };
	},
	"host:signIn": (raw, env) => {
		if (!isNonEmptyString(raw.accountId, 256)) return null;
		return { ...env, type: "host:signIn", accountId: raw.accountId };
	},
	"host:signOut": (raw, env) => {
		const reason = typeof raw.reason === "string" ? raw.reason.slice(0, 256) : undefined;
		return { ...env, type: "host:signOut", ...(reason !== undefined ? { reason } : {}) };
	},
	"host:revoke": (raw, env) => {
		if (!isNonEmptyString(raw.reason, 256)) return null;
		return { ...env, type: "host:revoke", reason: raw.reason };
	},
	"host:phoneRail": (raw, env) => {
		if (raw.override !== null && !isPlainObject(raw.override)) return null;
		return { ...env, type: "host:phoneRail", override: raw.override as PhoneRailOverrideInput | null };
	},
	"host:navigate": (raw, env) => {
		if (!isNonEmptyString(raw.href, 2048) || !raw.href.startsWith("/")) return null;
		const replace = typeof raw.replace === "boolean" ? raw.replace : undefined;
		return { ...env, type: "host:navigate", href: raw.href, ...(replace !== undefined ? { replace } : {}) };
	},
	"host:rpcResponse": (raw, env) => {
		if (!isNonEmptyString(raw.rpcId, 128) || typeof raw.ok !== "boolean") return null;
		const error = typeof raw.error === "string" ? raw.error.slice(0, 512) : undefined;
		return {
			...env,
			type: "host:rpcResponse",
			rpcId: raw.rpcId,
			ok: raw.ok,
			...(raw.result !== undefined ? { result: raw.result } : {}),
			...(error !== undefined ? { error } : {}),
		};
	},
	"host:disconnect": (raw, env) => {
		const reason = typeof raw.reason === "string" ? raw.reason.slice(0, 256) : undefined;
		return { ...env, type: "host:disconnect", ...(reason !== undefined ? { reason } : {}) };
	},
};

export function parseHostToPageMessage(raw: unknown): HostToPageMessage | null {
	if (!isPlainObject(raw)) return null;
	if (raw.channel !== HOST_BRIDGE_CHANNEL || raw.version !== HOST_BRIDGE_VERSION) return null;
	if (!isNonEmptyString(raw.type, 64) || !isNonEmptyString(raw.sessionId, 128)) return null;
	const parser = HOST_MESSAGE_PARSERS[raw.type];
	if (!parser) return null;
	return parser(raw, {
		channel: HOST_BRIDGE_CHANNEL,
		version: HOST_BRIDGE_VERSION,
		sessionId: raw.sessionId,
	});
}
