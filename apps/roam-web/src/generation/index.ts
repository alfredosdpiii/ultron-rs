export interface GenerationEventPayload {
	readonly generationNum: number;
	readonly generationId: string;
	readonly serverPid: number;
	readonly kind: "initial" | "live_reload" | "restart_required";
	readonly affectedPlugins: readonly string[];
	readonly restartNeeded: readonly string[];
	readonly publishedAtMs: number;
}

export interface LoadedBundleState {
	readonly pluginId: string;
	readonly generationNum: number;
	readonly bundleUrl: string;
	readonly source: string;
}

export interface GenerationControllerState {
	readonly generationNum: number;
	readonly generationId: string;
	readonly serverPid: number;
	readonly stale: boolean;
	readonly staleReason: string | null;
	readonly restartNeeded: readonly string[];
	readonly bundles: Readonly<Record<string, LoadedBundleState>>;
	readonly reloadCount: number;
}

export interface GenerationTransitionResult {
	readonly action: "no_op" | "reloaded" | "restart_required" | "stale_tab" | "ignored_out_of_order";
	readonly generationNum: number;
	readonly serverPid: number;
	readonly reloadedPlugins: readonly string[];
	readonly restartNeeded: readonly string[];
	readonly staleReason: string | null;
}

export type BundleLoader = (pluginId: string, generationNum: number, bundleUrl: string) => Promise<string>;

export interface GenerationControllerOptions {
	readonly initialGenerationNum?: number;
	readonly initialServerPid: number;
	readonly bundleBasePath?: string;
	readonly loadBundle: BundleLoader;
	readonly onStateChange?: (state: GenerationControllerState) => void;
}

export interface GenerationController {
	readonly state: () => GenerationControllerState;
	readonly applyEvent: (event: GenerationEventPayload) => Promise<GenerationTransitionResult>;
	readonly markReloadedAfterRestart: (nextServerPid: number, nextGenerationNum: number) => void;
	readonly isTabStale: () => boolean;
}

export function buildPluginBundleUrl(basePath: string, pluginId: string, generationNum: number): string {
	const trimmed = basePath.endsWith("/") ? basePath.slice(0, -1) : basePath;
	return `${trimmed}/plugins/${encodeURIComponent(pluginId)}/web.js?gen=${generationNum}`;
}

class LiveGenerationController implements GenerationController {
	private generationNum: number;
	private generationId: string;
	private serverPid: number;
	private stale = false;
	private staleReason: string | null = null;
	private restartNeeded: string[] = [];
	private reloadCount = 0;
	private readonly bundles: Record<string, LoadedBundleState> = {};
	private readonly options: GenerationControllerOptions;

	constructor(options: GenerationControllerOptions) {
		this.options = options;
		this.generationNum = options.initialGenerationNum ?? 1;
		this.generationId = `gen_${this.generationNum}`;
		this.serverPid = options.initialServerPid;
	}

	readonly state = (): GenerationControllerState => ({
		generationNum: this.generationNum,
		generationId: this.generationId,
		serverPid: this.serverPid,
		stale: this.stale,
		staleReason: this.staleReason,
		restartNeeded: [...this.restartNeeded],
		bundles: { ...this.bundles },
		reloadCount: this.reloadCount,
	});

	readonly isTabStale = (): boolean => this.stale;

	readonly markReloadedAfterRestart = (nextServerPid: number, nextGenerationNum: number): void => {
		this.serverPid = nextServerPid;
		this.generationNum = nextGenerationNum;
		this.generationId = `gen_${nextGenerationNum}`;
		this.stale = false;
		this.staleReason = null;
		this.restartNeeded = [];
		this.notify();
	};

	readonly applyEvent = async (event: GenerationEventPayload): Promise<GenerationTransitionResult> => {
		const immediate = this.classifyImmediate(event);
		if (immediate !== null) {
			return immediate;
		}
		return this.reloadAffectedBundles(event);
	};

	private notify(): void {
		this.options.onStateChange?.(this.state());
	}

	private makeResult(
		action: GenerationTransitionResult["action"],
		reloadedPlugins: readonly string[],
	): GenerationTransitionResult {
		return {
			action,
			generationNum: this.generationNum,
			serverPid: this.serverPid,
			reloadedPlugins,
			restartNeeded: [...this.restartNeeded],
			staleReason: this.staleReason,
		};
	}

	private markStale(reason: string): GenerationTransitionResult {
		this.stale = true;
		this.staleReason = reason;
		this.notify();
		return this.makeResult("stale_tab", []);
	}

	private classifyImmediate(event: GenerationEventPayload): GenerationTransitionResult | null {
		if (event.kind === "restart_required") {
			this.restartNeeded = [...event.restartNeeded];
			this.notify();
			return this.makeResult("restart_required", []);
		}
		if (this.serverPid > 0 && event.serverPid > 0 && event.serverPid !== this.serverPid) {
			return this.markStale(
				`server PID changed (${this.serverPid} -> ${event.serverPid}); full page reload required`,
			);
		}
		if (event.generationNum < this.generationNum) {
			return this.makeResult("ignored_out_of_order", []);
		}
		if (event.generationNum === this.generationNum) {
			return this.makeResult("no_op", []);
		}
		if (event.generationNum > this.generationNum + 1) {
			return this.markStale(`tab missed intermediate generation (${this.generationNum} -> ${event.generationNum})`);
		}
		return null;
	}

	private async reloadAffectedBundles(event: GenerationEventPayload): Promise<GenerationTransitionResult> {
		const staged: Record<string, LoadedBundleState> = {};
		for (const pluginId of event.affectedPlugins) {
			const bundleUrl = buildPluginBundleUrl(this.options.bundleBasePath ?? "/_ultron-roam", pluginId, event.generationNum);
			const source = await this.options.loadBundle(pluginId, event.generationNum, bundleUrl);
			staged[pluginId] = { pluginId, generationNum: event.generationNum, bundleUrl, source };
		}
		for (const [pluginId, loaded] of Object.entries(staged)) {
			this.bundles[pluginId] = loaded;
		}
		this.generationNum = event.generationNum;
		this.generationId = event.generationId || `gen_${event.generationNum}`;
		this.restartNeeded = [];
		this.stale = false;
		this.staleReason = null;
		this.reloadCount += 1;
		this.notify();
		return this.makeResult("reloaded", Object.keys(staged));
	}
}

export function createGenerationController(options: GenerationControllerOptions): GenerationController {
	return new LiveGenerationController(options);
}
