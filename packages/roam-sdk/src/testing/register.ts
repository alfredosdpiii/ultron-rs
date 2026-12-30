import { resolveDualNameSpecifier, UnsupportedModuleError } from "../node/resolver.ts";

export type BridgeRefusalCode =
	| "disposed"
	| "reentrant"
	| "non-serializable"
	| "cancelled"
	| "reserved-namespace"
	| "unsupported-module"
	| "registration-order";

export class BridgeRefusalError extends Error {
	readonly code: BridgeRefusalCode;

	constructor(code: BridgeRefusalCode, message: string) {
		super(`${code}: ${message}`);
		this.name = "BridgeRefusalError";
		this.code = code;
	}
}

function assertObjectSerializable(obj: object, seen: Set<object>): void {
	if (seen.has(obj)) {
		throw new BridgeRefusalError("non-serializable", "cyclic object reference is not JSON-serializable");
	}
	seen.add(obj);
	if (Array.isArray(obj)) {
		for (const item of obj) assertSerializable(item, seen);
		seen.delete(obj);
		return;
	}
	const proto = Object.getPrototypeOf(obj);
	if (proto !== Object.prototype && proto !== null) {
		throw new BridgeRefusalError("non-serializable", "class instance or exotic object is not plain JSON");
	}
	for (const entryVal of Object.values(obj as Record<string, unknown>)) {
		assertSerializable(entryVal, seen);
	}
	seen.delete(obj);
}

export function assertSerializable(value: unknown, seen: Set<object> = new Set()): void {
	if (value === null) return;
	switch (typeof value) {
		case "boolean":
		case "string":
			return;
		case "number":
			if (!Number.isFinite(value)) {
				throw new BridgeRefusalError("non-serializable", "non-finite number is not JSON-serializable");
			}
			return;
		case "object":
			assertObjectSerializable(value as object, seen);
			return;
		default:
			throw new BridgeRefusalError("non-serializable", `value of type ${typeof value} is not JSON-serializable`);
	}
}

export function isReservedPluginName(name: string): boolean {
	return name === "pi" || name.startsWith("pi.");
}

export interface RegisterTxContext {
	readonly txId: string;
	readonly signal: AbortSignal;
	read(key: string): unknown;
	call(op: string, payload: unknown): unknown;
}

export type ActionHandler = (payload: unknown, ctx: RegisterTxContext) => unknown | Promise<unknown>;
export type OfferHandler = (payload: unknown, ctx: RegisterTxContext) => unknown | Promise<unknown>;

export interface PluginRegisterApi {
	readonly pluginName: string;
	registerAction(name: string, handler: ActionHandler): void;
	registerOffer(name: string, handler: OfferHandler): void;
	resolveModule(specifier: string): string;
	onDispose(fn: () => void): void;
}

export interface RegisterFixture {
	readonly pluginName: string;
	readonly actions: ReadonlyMap<string, ActionHandler>;
	readonly offers: ReadonlyMap<string, OfferHandler>;
	readonly state: ReadonlyMap<string, unknown>;
	readonly revision: number;
	register(setup: (api: PluginRegisterApi) => unknown): void;
	invokeAction(name: string, payload: unknown, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly result: unknown; readonly revision: number }>;
	invokeOffer(name: string, payload: unknown, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly result: unknown; readonly revision: number }>;
	dispose(): void;
}

function linkAbortSignal(parent?: AbortSignal): AbortController {
	const controller = new AbortController();
	if (!parent) return controller;
	if (parent.aborted) controller.abort();
	else parent.addEventListener("abort", () => controller.abort(), { once: true });
	return controller;
}

function isThenable(value: unknown): boolean {
	return value !== null && typeof value === "object" && "then" in (value as Record<string, unknown>);
}

class RegisterFixtureImpl implements RegisterFixture {
	readonly pluginName: string;
	readonly actions = new Map<string, ActionHandler>();
	readonly offers = new Map<string, OfferHandler>();
	readonly state: Map<string, unknown>;
	private readonly disposers: Array<() => void> = [];
	private sealed = false;
	private disposed = false;
	private inCallback = false;
	private rev = 0;
	private txSeq = 0;

	constructor(pluginName: string, initialState?: Record<string, unknown>) {
		if (isReservedPluginName(pluginName)) {
			throw new BridgeRefusalError("reserved-namespace", `third-party plugin cannot claim reserved namespace "${pluginName}"`);
		}
		this.pluginName = pluginName;
		this.state = new Map<string, unknown>(Object.entries(initialState ?? {}));
	}

	get revision(): number {
		return this.rev;
	}

	private assertLive(signal?: AbortSignal): void {
		if (this.disposed) {
			throw new BridgeRefusalError("disposed", `plugin "${this.pluginName}" has been disposed`);
		}
		if (signal?.aborted) {
			throw new BridgeRefusalError("cancelled", "transaction was cancelled");
		}
	}

	private makeTxContext(signal: AbortSignal, staged: Map<string, unknown>, onWrite: () => void): RegisterTxContext {
		const txId = `tx-${++this.txSeq}`;
		return {
			txId,
			signal,
			read: (key: string) => {
				this.assertLive(signal);
				return staged.has(key) ? staged.get(key) : this.state.get(key);
			},
			call: (op: string, args: unknown) => {
				this.assertLive(signal);
				assertSerializable(args);
				return this.applyStagedOp(op, args, staged, onWrite);
			},
		};
	}

	private applyStagedOp(op: string, args: unknown, staged: Map<string, unknown>, onWrite: () => void): unknown {
		if (op === "set" && typeof args === "object" && args !== null && !Array.isArray(args)) {
			const rec = args as Record<string, unknown>;
			if (typeof rec.key === "string") {
				staged.set(rec.key, rec.value);
				onWrite();
				return { key: rec.key, value: rec.value };
			}
		}
		return { op, ok: true };
	}

	private async runTx(
		handler: ActionHandler | OfferHandler,
		payload: unknown,
		signal?: AbortSignal,
	): Promise<{ readonly result: unknown; readonly revision: number }> {
		this.assertLive(signal);
		if (this.inCallback) {
			throw new BridgeRefusalError("reentrant", "reentrant callback invocation is forbidden inside an active transaction");
		}
		assertSerializable(payload);
		const controller = linkAbortSignal(signal);
		const staged = new Map<string, unknown>();
		let wrote = false;
		const ctx = this.makeTxContext(controller.signal, staged, () => {
			wrote = true;
		});
		this.inCallback = true;
		try {
			const result = await handler(payload, ctx);
			this.assertLive(controller.signal);
			assertSerializable(result);
			if (wrote) {
				for (const [k, v] of staged.entries()) this.state.set(k, v);
				this.rev += 1;
			}
			return { result, revision: this.rev };
		} finally {
			this.inCallback = false;
		}
	}

	private buildRegisterApi(): PluginRegisterApi {
		return {
			pluginName: this.pluginName,
			registerAction: (name, handler) => {
				if (this.sealed) {
					throw new BridgeRefusalError("registration-order", `late registerAction("${name}") after synchronous declaration`);
				}
				this.actions.set(name, handler);
			},
			registerOffer: (name, handler) => {
				if (this.sealed) {
					throw new BridgeRefusalError("registration-order", `late registerOffer("${name}") after synchronous declaration`);
				}
				this.offers.set(name, handler);
			},
			resolveModule: (specifier) => this.resolvePluginModule(specifier),
			onDispose: (fn) => {
				this.disposers.push(fn);
			},
		};
	}

	private resolvePluginModule(specifier: string): string {
		try {
			const resolved = resolveDualNameSpecifier(specifier);
			if (!resolved) {
				throw new BridgeRefusalError("unsupported-module", `module "${specifier}" is not exposed to plugins`);
			}
			return resolved;
		} catch (err) {
			if (err instanceof UnsupportedModuleError) {
				throw new BridgeRefusalError("unsupported-module", err.message);
			}
			throw err;
		}
	}

	register(setup: (api: PluginRegisterApi) => unknown): void {
		if (this.disposed) {
			throw new BridgeRefusalError("disposed", "cannot register after disposal");
		}
		if (this.sealed) {
			throw new BridgeRefusalError("registration-order", "register() may only run once during synchronous declaration");
		}
		const ret = setup(this.buildRegisterApi());
		this.sealed = true;
		if (isThenable(ret)) {
			throw new BridgeRefusalError("registration-order", "register() must be synchronous and must not return a Promise");
		}
	}

	async invokeAction(name: string, payload: unknown, opts?: { readonly signal?: AbortSignal }) {
		if (!this.sealed) {
			throw new BridgeRefusalError("registration-order", "cannot invoke action before register() completes");
		}
		const handler = this.actions.get(name);
		if (!handler) throw new Error(`unknown action "${name}"`);
		return this.runTx(handler, payload, opts?.signal);
	}

	async invokeOffer(name: string, payload: unknown, opts?: { readonly signal?: AbortSignal }) {
		if (!this.sealed) {
			throw new BridgeRefusalError("registration-order", "cannot invoke offer before register() completes");
		}
		const handler = this.offers.get(name);
		if (!handler) throw new Error(`unknown offer "${name}"`);
		return this.runTx(handler, payload, opts?.signal);
	}

	dispose(): void {
		if (this.disposed) return;
		this.disposed = true;
		for (const fn of this.disposers) fn();
	}
}

export function createRegisterFixture(pluginName: string, initialState?: Record<string, unknown>): RegisterFixture {
	return new RegisterFixtureImpl(pluginName, initialState);
}
