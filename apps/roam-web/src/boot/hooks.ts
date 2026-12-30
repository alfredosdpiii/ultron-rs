import { useEffect, useRef, useSyncExternalStore } from "react";
import type { ConnectionState, RouteScope } from "@ultron/roam/v1/web";
import type { ChordBrowserClient } from "../client/index.ts";
import type { PageRouterController } from "../router/index.ts";

export function useMountEffect(effect: () => (() => void) | void): void {
	const fnRef = useRef(effect);
	fnRef.current = effect;
	useEffect(() => fnRef.current(), []);
}

export function useRouteScope(router: PageRouterController): RouteScope {
	return useSyncExternalStore(
		(cb) => router.subscribe(cb),
		() => router.current(),
		() => router.current(),
	);
}

export type ClientSnapshot = {
	readonly state: ConnectionState;
	readonly activeSubs: number;
	readonly generation: number;
};

export function useChordClientState(client: ChordBrowserClient): ClientSnapshot {
	const snapRef = useRef<ClientSnapshot>({
		state: client.state(),
		activeSubs: client.activeSubscriptionCount(),
		generation: client.generation(),
	});
	return useSyncExternalStore(
		(cb) =>
			client.onStateChange((state, activeSubs, generation) => {
				snapRef.current = { state, activeSubs, generation };
				cb();
			}),
		() => snapRef.current,
		() => snapRef.current,
	);
}
