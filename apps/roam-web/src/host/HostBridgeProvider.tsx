import {
	createHostBridgeClient,
	createWindowParentTransport,
	type HostBridgeClient,
	type HostBridgeSnapshot,
} from "@ultron/roam/host";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { writeStoredBearerToken } from "../frame/model.ts";
import type { PageRouterController } from "../router/index.ts";
import { HostBridgeContext } from "./context.ts";

declare global {
	interface Window {
		__ROAM_HOST_BRIDGE__?: HostBridgeClient;
	}
}

export function HostBridgeProvider({
	router,
	children,
}: {
	readonly router: PageRouterController;
	readonly children: ReactNode;
}): ReactNode {
	const [client] = useState<HostBridgeClient>(() => {
		const win = typeof window !== "undefined" ? window : null;
		const transport = createWindowParentTransport(win);
		return createHostBridgeClient({
			transport,
			standalone: transport === null,
			initialRoute: router.current().path,
			onRevoke: () => {
				writeStoredBearerToken(null);
			},
			onHostNavigate: (href, replace) => {
				router.navigate({ path: href, replace });
			},
		});
	});

	const [snapshot, setSnapshot] = useState<HostBridgeSnapshot>(() => client.getSnapshot());

	useMountEffect(() => {
		if (typeof window !== "undefined") {
			window.__ROAM_HOST_BRIDGE__ = client;
		}
		const unsubscribeBridge = client.subscribe(setSnapshot);
		const unsubscribeRouter = router.subscribe((scope) => {
			client.notifyRoute(scope.path);
		});
		setSnapshot(client.getSnapshot());
		return () => {
			unsubscribeRouter();
			unsubscribeBridge();
			client.dispose();
			if (typeof window !== "undefined" && window.__ROAM_HOST_BRIDGE__ === client) {
				delete window.__ROAM_HOST_BRIDGE__;
			}
		};
	});

	return <HostBridgeContext.Provider value={{ client, snapshot }}>{children}</HostBridgeContext.Provider>;
}
