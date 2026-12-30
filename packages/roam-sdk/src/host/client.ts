import {
	defaultPhoneRailOverride,
	defaultSignInState,
	mergeCapabilitiesMonotonic,
	normalizeOrigin,
	normalizePhoneRailOverride,
	parseHostToPageMessage,
} from "./protocol.ts";
import {
	HOST_BRIDGE_CHANNEL,
	HOST_BRIDGE_VERSION,
	type ConnectedHostShellKind,
	type HostBridgeClientOptions,
	type HostBridgeMode,
	type HostBridgeSnapshot,
	type HostCapability,
	type HostIncomingEvent,
	type HostMessageSourceLike,
	type HostShellKind,
	type HostSignInState,
	type HostToPageMessage,
	type HostTransport,
	type NavigationHandoffRequest,
	type NavigationHandoffResult,
	type PageToHostMessage,
	type PhoneRailOverride,
	type PhoneRailOverrideInput,
} from "./types.ts";

type PendingRpc = {
	readonly resolve: (value: unknown) => void;
	readonly reject: (error: Error) => void;
	readonly timer: ReturnType<typeof setTimeout> | null;
};

export type BrowserWindowLike = {
	readonly parent?: HostMessageSourceLike & {
		readonly postMessage?: (message: unknown, targetOrigin: string) => void;
	};
	readonly location?: { readonly origin?: string };
	readonly addEventListener?: (type: "message", listener: (event: MessageEvent) => void) => void;
	readonly removeEventListener?: (type: "message", listener: (event: MessageEvent) => void) => void;
};

const CAP_HOST_SIGN_IN: HostCapability = "hostSignIn";
const CAP_NAV_HANDOFF: HostCapability = "navigationHandoff";
const CAP_PHONE_RAIL: HostCapability = "phoneRailOverride";
const CAP_EXTERNAL_OPEN: HostCapability = "externalOpen";
const CAP_CLIPBOARD: HostCapability = "clipboard";

export function createWindowParentTransport(
	win: BrowserWindowLike | null | undefined,
	initialOrigin?: string | null,
): HostTransport | null {
	if (!win || !win.parent || Object.is(win.parent, win)) {
		return null;
	}
	const parent = win.parent;
	if (!parent.postMessage || !win.addEventListener) {
		return null;
	}
	return {
		expectedSource: parent,
		initialOrigin: normalizeOrigin(initialOrigin) ?? normalizeOrigin(win.location?.origin),
		postMessage(message, targetOrigin) {
			parent.postMessage?.(message, targetOrigin);
		},
		subscribe(listener) {
			const handler = (event: MessageEvent) => {
				listener({
					data: event.data,
					origin: event.origin,
					source: event.source,
				});
			};
			win.addEventListener?.("message", handler);
			return () => {
				win.removeEventListener?.("message", handler);
			};
		},
	};
}

type SessionMessage = Exclude<HostToPageMessage, { type: "host:hello" }>;
type SessionHandlerMap = {
	readonly [K in SessionMessage["type"]]: (
		client: HostBridgeClient,
		msg: Extract<SessionMessage, { type: K }>,
	) => boolean;
};

const SESSION_HANDLERS: SessionHandlerMap = {
	"host:caps": (c, m) => c.applyCaps(m),
	"host:signIn": (c, m) => c.applySignIn(m),
	"host:signOut": (c, m) => c.applySignOut(m.reason ?? "host-sign-out"),
	"host:revoke": (c, m) => c.applySignOut(m.reason),
	"host:phoneRail": (c, m) => c.applyHostPhoneRail(m),
	"host:navigate": (c, m) => c.applyHostNavigate(m),
	"host:rpcResponse": (c, m) => c.applyRpcResponse(m),
	"host:disconnect": (c, m) => c.applyDisconnect(m.reason ?? "host-disconnect"),
};

export class HostBridgeClient {
	private readonly transport: HostTransport | null;
	private readonly rpcTimeoutMs: number;
	private readonly hooks: HostBridgeClientOptions;

	private boundSource: HostMessageSourceLike | null = null;
	private boundOrigin: string | null = null;
	private mode: HostBridgeMode;
	private hostKind: HostShellKind = "standalone";
	private sessionId: string | null = null;
	private handshakeSeq = 0;
	private capabilities: readonly HostCapability[] = [];
	private signIn: HostSignInState = defaultSignInState();
	private phoneRail: PhoneRailOverride = defaultPhoneRailOverride();
	private lastRoute: string;
	private rejectedSpoofedCount = 0;
	private ignoredUnknownCount = 0;
	private rpcCompletedCount = 0;
	private lastError: string | null = null;

	private rpcSeq = 0;
	private readonly pendingRpcs = new Map<string, PendingRpc>();
	private readonly listeners = new Set<(snapshot: HostBridgeSnapshot) => void>();
	private unsubscribeTransport: (() => void) | null = null;
	private disposed = false;

	constructor(options: HostBridgeClientOptions = {}) {
		this.hooks = options;
		this.rpcTimeoutMs = options.rpcTimeoutMs ?? 5000;
		this.lastRoute = options.initialRoute ?? "/";

		if (options.standalone || !options.transport || !options.transport.expectedSource) {
			this.transport = null;
			this.mode = "standalone";
			this.hostKind = "standalone";
			return;
		}
		this.transport = options.transport;
		this.boundSource = options.transport.expectedSource;
		this.boundOrigin = normalizeOrigin(options.expectedOrigin ?? options.transport.initialOrigin ?? null);
		this.mode = "handshaking";
		this.unsubscribeTransport = this.transport.subscribe((event) => {
			this.handleIncomingEvent(event);
		});
	}

	getSnapshot(): HostBridgeSnapshot {
		return {
			mode: this.mode,
			hostKind: this.hostKind,
			boundOrigin: this.boundOrigin,
			sessionId: this.sessionId,
			handshakeSeq: this.handshakeSeq,
			capabilities: this.capabilities,
			signIn: this.signIn,
			phoneRail: this.phoneRail,
			lastRoute: this.lastRoute,
			rejectedSpoofedCount: this.rejectedSpoofedCount,
			ignoredUnknownCount: this.ignoredUnknownCount,
			rpcCompletedCount: this.rpcCompletedCount,
			lastError: this.lastError,
		};
	}

	isStandalone(): boolean {
		return this.mode === "standalone";
	}

	hasCapability(capability: HostCapability): boolean {
		return this.mode === "connected" && this.capabilities.includes(capability);
	}

	subscribe(listener: (snapshot: HostBridgeSnapshot) => void): () => void {
		this.listeners.add(listener);
		return () => {
			this.listeners.delete(listener);
		};
	}

	private emit(): void {
		const snap = this.getSnapshot();
		for (const listener of this.listeners) {
			listener(snap);
		}
	}

	private ignoreUnknown(): false {
		this.ignoredUnknownCount += 1;
		this.emit();
		return false;
	}

	private postToHost(message: PageToHostMessage): boolean {
		if (!this.transport || !this.boundOrigin || this.disposed) return false;
		try {
			this.transport.postMessage(message, this.boundOrigin);
			return true;
		} catch (err) {
			this.lastError = err instanceof Error ? err.message : String(err);
			this.emit();
			return false;
		}
	}

	handleIncomingEvent(event: HostIncomingEvent): boolean {
		if (this.disposed || this.mode === "standalone" || !this.transport) {
			this.ignoredUnknownCount += 1;
			return false;
		}
		const eventOrigin = normalizeOrigin(event.origin);
		const sourceOk = event.source !== null && event.source === this.boundSource;
		const originOk = eventOrigin !== null && (this.boundOrigin === null || eventOrigin === this.boundOrigin);
		if (!sourceOk || !originOk) {
			this.rejectedSpoofedCount += 1;
			this.emit();
			return false;
		}
		const parsed = parseHostToPageMessage(event.data);
		if (!parsed) return this.ignoreUnknown();
		if (parsed.type === "host:hello") return this.applyHello(parsed, eventOrigin);
		if (this.mode !== "connected" || parsed.sessionId !== this.sessionId) return this.ignoreUnknown();
		const handler = SESSION_HANDLERS[parsed.type] as (c: HostBridgeClient, m: SessionMessage) => boolean;
		return handler(this, parsed);
	}

	applyCaps(msg: Extract<HostToPageMessage, { type: "host:caps" }>): boolean {
		if (msg.seq < this.handshakeSeq) return this.ignoreUnknown();
		this.handshakeSeq = msg.seq;
		this.capabilities = mergeCapabilitiesMonotonic(this.capabilities, msg.capabilities);
		this.emit();
		return true;
	}

	applySignIn(msg: Extract<HostToPageMessage, { type: "host:signIn" }>): boolean {
		if (!this.hasCapability(CAP_HOST_SIGN_IN)) return this.ignoreUnknown();
		this.signIn = {
			custody: "host",
			authenticated: true,
			hostKind: this.hostKind,
			accountId: msg.accountId,
			sessionId: msg.sessionId,
			revokedReason: null,
			revision: this.signIn.revision + 1,
		};
		this.hooks.onSignInChange?.(this.signIn);
		this.emit();
		return true;
	}

	applySignOut(reason: string): boolean {
		if (!this.hasCapability(CAP_HOST_SIGN_IN)) return this.ignoreUnknown();
		this.revokeHostSignIn(reason, true);
		return true;
	}

	applyHostPhoneRail(msg: Extract<HostToPageMessage, { type: "host:phoneRail" }>): boolean {
		if (!this.hasCapability(CAP_PHONE_RAIL)) return this.ignoreUnknown();
		this.phoneRail = normalizePhoneRailOverride(msg.override, this.phoneRail.revision + 1);
		this.hooks.onPhoneRailChange?.(this.phoneRail);
		this.emit();
		return true;
	}

	applyHostNavigate(msg: Extract<HostToPageMessage, { type: "host:navigate" }>): boolean {
		if (!this.hasCapability(CAP_NAV_HANDOFF)) return this.ignoreUnknown();
		this.lastRoute = msg.href;
		this.hooks.onHostNavigate?.(msg.href, Boolean(msg.replace));
		this.emit();
		return true;
	}

	applyRpcResponse(msg: Extract<HostToPageMessage, { type: "host:rpcResponse" }>): boolean {
		const pending = this.pendingRpcs.get(msg.rpcId);
		if (!pending) return this.ignoreUnknown();
		this.pendingRpcs.delete(msg.rpcId);
		if (pending.timer) clearTimeout(pending.timer);
		this.rpcCompletedCount += 1;
		if (msg.ok) pending.resolve(msg.result);
		else pending.reject(new Error(msg.error ?? "host rpc failed"));
		this.emit();
		return true;
	}

	applyDisconnect(reason: string): boolean {
		this.clearPendingRpcs(reason);
		this.mode = "disconnected";
		this.capabilities = [];
		this.sessionId = null;
		this.handshakeSeq = 0;
		this.phoneRail = defaultPhoneRailOverride(this.phoneRail.revision + 1);
		this.hooks.onPhoneRailChange?.(this.phoneRail);
		this.revokeHostSignIn(reason, false);
		this.emit();
		return true;
	}

	private resetForNewSession(): void {
		this.clearPendingRpcs("host session replaced");
		if (this.signIn.authenticated || this.signIn.custody === "host") {
			this.revokeHostSignIn("host-session-replaced", false);
		}
		this.phoneRail = defaultPhoneRailOverride(this.phoneRail.revision + 1);
		this.capabilities = [];
	}

	applyHello(
		msg: Extract<HostToPageMessage, { type: "host:hello" }>,
		eventOrigin: string,
	): boolean {
		const isSameSession = this.mode === "connected" && this.sessionId === msg.sessionId;
		if (isSameSession && msg.seq < this.handshakeSeq) return this.ignoreUnknown();
		if (this.sessionId !== null && this.sessionId !== msg.sessionId) this.resetForNewSession();

		if (this.boundOrigin === null) this.boundOrigin = eventOrigin;
		this.mode = "connected";
		this.hostKind = msg.hostKind as ConnectedHostShellKind;
		this.sessionId = msg.sessionId;
		this.handshakeSeq = msg.seq;
		this.capabilities = isSameSession
			? mergeCapabilitiesMonotonic(this.capabilities, msg.capabilities)
			: msg.capabilities;
		this.lastError = null;

		if (this.capabilities.includes(CAP_HOST_SIGN_IN) && this.signIn.custody !== "host") {
			this.signIn = {
				...this.signIn,
				custody: "host",
				hostKind: this.hostKind,
				sessionId: this.sessionId,
				revision: this.signIn.revision + 1,
			};
			this.hooks.onSignInChange?.(this.signIn);
		}

		this.postToHost({
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "page:ready",
			sessionId: msg.sessionId,
			seq: msg.seq,
			route: this.lastRoute,
		});
		this.emit();
		return true;
	}

	private revokeHostSignIn(reason: string, shouldEmit: boolean): void {
		const previousAccountId = this.signIn.accountId;
		this.signIn = {
			custody: this.mode === "connected" && this.capabilities.includes(CAP_HOST_SIGN_IN) ? "host" : "page",
			authenticated: false,
			hostKind: this.mode === "connected" ? this.hostKind : "standalone",
			accountId: null,
			sessionId: this.mode === "connected" ? this.sessionId : null,
			revokedReason: reason,
			revision: this.signIn.revision + 1,
		};
		this.hooks.onRevoke?.(reason, previousAccountId);
		this.hooks.onSignInChange?.(this.signIn);
		if (shouldEmit) this.emit();
	}

	private clearPendingRpcs(reason: string): void {
		for (const [id, pending] of this.pendingRpcs) {
			if (pending.timer) clearTimeout(pending.timer);
			pending.reject(new Error(reason));
			this.pendingRpcs.delete(id);
		}
	}

	notifyRoute(href: string): void {
		this.lastRoute = href;
		if (this.mode !== "connected" || !this.sessionId || !this.hasCapability(CAP_NAV_HANDOFF)) {
			return;
		}
		this.postToHost({
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "page:route",
			sessionId: this.sessionId,
			href,
		});
	}

	notifySignedOut(): void {
		if (this.mode !== "connected" || !this.sessionId || !this.hasCapability(CAP_HOST_SIGN_IN)) {
			return;
		}
		this.postToHost({
			channel: HOST_BRIDGE_CHANNEL,
			version: HOST_BRIDGE_VERSION,
			type: "page:signedOut",
			sessionId: this.sessionId,
		});
	}

	applyPhoneRailOverride(input: PhoneRailOverrideInput | null): PhoneRailOverride {
		if (!this.hasCapability(CAP_PHONE_RAIL)) {
			return this.phoneRail;
		}
		this.phoneRail = normalizePhoneRailOverride(input, this.phoneRail.revision + 1);
		this.hooks.onPhoneRailChange?.(this.phoneRail);
		this.emit();
		return this.phoneRail;
	}

	async requestRpc<T = unknown>(method: string, params?: unknown): Promise<T> {
		if (this.mode !== "connected" || !this.sessionId || !this.transport || !this.boundOrigin) {
			throw new Error("host bridge is not connected");
		}
		const rpcId = `rpc-${++this.rpcSeq}`;
		const sessionId = this.sessionId;
		return new Promise<T>((resolve, reject) => {
			const timer =
				this.rpcTimeoutMs > 0
					? setTimeout(() => {
							if (!this.pendingRpcs.has(rpcId)) return;
							this.pendingRpcs.delete(rpcId);
							reject(new Error(`host rpc timeout: ${method}`));
						}, this.rpcTimeoutMs)
					: null;
			this.pendingRpcs.set(rpcId, {
				resolve: (v) => resolve(v as T),
				reject,
				timer,
			});
			const sent = this.postToHost({
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "page:rpcRequest",
				sessionId,
				rpcId,
				method,
				...(params !== undefined ? { params } : {}),
			});
			if (!sent) {
				if (timer) clearTimeout(timer);
				this.pendingRpcs.delete(rpcId);
				reject(new Error("failed to post host rpc request"));
			}
		});
	}

	async requestNavigationHandoff(request: NavigationHandoffRequest): Promise<NavigationHandoffResult> {
		const target = request.target ?? "in-place";
		if (this.mode !== "connected" || !this.hasCapability(CAP_NAV_HANDOFF)) {
			return {
				handled: false,
				fallback: "router",
				resolvedHref: request.href,
				reason: this.mode === "standalone" ? "standalone" : "capability-unavailable",
			};
		}
		try {
			const res = await this.requestRpc<{
				handled?: boolean;
				resolvedHref?: string;
				reason?: string;
			}>("navigation.handoff", {
				href: request.href,
				target,
				replace: Boolean(request.replace),
			});
			const handled = Boolean(res?.handled);
			const resolvedHref = typeof res?.resolvedHref === "string" ? res.resolvedHref : request.href;
			if (handled) {
				this.lastRoute = resolvedHref;
				this.emit();
			}
			return {
				handled,
				fallback: handled ? "none" : "router",
				resolvedHref,
				...(typeof res?.reason === "string" ? { reason: res.reason } : {}),
			};
		} catch (err) {
			return {
				handled: false,
				fallback: "router",
				resolvedHref: request.href,
				reason: err instanceof Error ? err.message : String(err),
			};
		}
	}

	async requestExternalOpen(url: string): Promise<{ readonly opened: boolean; readonly error?: string }> {
		if (!this.hasCapability(CAP_EXTERNAL_OPEN)) return { opened: false, error: "capability-unavailable" };
		try {
			const res = await this.requestRpc<{ opened?: boolean }>("external.open", { url });
			return { opened: Boolean(res?.opened) };
		} catch (err) {
			return { opened: false, error: err instanceof Error ? err.message : String(err) };
		}
	}

	async requestClipboardWrite(text: string): Promise<{ readonly ok: boolean; readonly error?: string }> {
		if (!this.hasCapability(CAP_CLIPBOARD)) return { ok: false, error: "capability-unavailable" };
		try {
			const res = await this.requestRpc<{ ok?: boolean }>("clipboard.write", { text });
			return { ok: Boolean(res?.ok) };
		} catch (err) {
			return { ok: false, error: err instanceof Error ? err.message : String(err) };
		}
	}

	dispose(): void {
		if (this.disposed) return;
		if (this.mode === "connected" && this.sessionId) {
			this.postToHost({
				channel: HOST_BRIDGE_CHANNEL,
				version: HOST_BRIDGE_VERSION,
				type: "page:bye",
				sessionId: this.sessionId,
			});
		}
		this.disposed = true;
		this.unsubscribeTransport?.();
		this.unsubscribeTransport = null;
		this.clearPendingRpcs("host bridge disposed");
		if (this.signIn.authenticated || this.signIn.custody === "host") {
			this.revokeHostSignIn("host-bridge-disposed", false);
		}
		this.listeners.clear();
	}
}

export function createHostBridgeClient(options: HostBridgeClientOptions = {}): HostBridgeClient {
	return new HostBridgeClient(options);
}
