import type { ArticulatedOp } from "./articulated.ts";
import type { AgentHandoffMessage, InlineComment, PeerPresence } from "./model.ts";

export type MarkdownSyncMessage =
	| { readonly kind: "op"; readonly from: string; readonly op: ArticulatedOp; readonly sentAtMs: number; readonly restoredFromRev?: number }
	| { readonly kind: "sync_request"; readonly from: string; readonly knownOpIds: readonly string[] }
	| {
			readonly kind: "sync_response";
			readonly from: string;
			readonly ops: readonly ArticulatedOp[];
			readonly comments: readonly InlineComment[];
			readonly handoffMessages: readonly AgentHandoffMessage[];
	  }
	| { readonly kind: "comment"; readonly from: string; readonly comment: InlineComment }
	| { readonly kind: "handoff"; readonly from: string; readonly message: AgentHandoffMessage }
	| { readonly kind: "presence"; readonly from: string; readonly peer: PeerPresence };

export type MarkdownSyncTransport = {
	readonly send: (msg: MarkdownSyncMessage) => void;
	readonly onMessage: (listener: (msg: MarkdownSyncMessage) => void) => () => void;
	readonly disconnect: () => void;
	readonly reconnect: () => void;
	readonly close: () => void;
};

export function createBroadcastTransport(docId: string, clientId: string): MarkdownSyncTransport {
	const channelName = `ultron-roam-markdown:${docId}`;
	const listeners = new Set<(msg: MarkdownSyncMessage) => void>();
	let channel: BroadcastChannel | null = null;
	let connected = false;

	const openChannel = (): void => {
		if (typeof BroadcastChannel === "undefined" || channel !== null) return;
		const bc = new BroadcastChannel(channelName);
		bc.onmessage = (event: MessageEvent<MarkdownSyncMessage>) => {
			if (!connected) return;
			const msg = event.data;
			if (!msg || msg.from === clientId) return;
			for (const listener of listeners) {
				listener(msg);
			}
		};
		channel = bc;
		connected = true;
	};

	openChannel();

	return {
		send(msg) {
			if (!connected || !channel) return;
			channel.postMessage(msg);
		},
		onMessage(listener) {
			listeners.add(listener);
			return () => {
				listeners.delete(listener);
			};
		},
		disconnect() {
			connected = false;
			if (channel) {
				channel.close();
				channel = null;
			}
		},
		reconnect() {
			openChannel();
		},
		close() {
			connected = false;
			listeners.clear();
			if (channel) {
				channel.close();
				channel = null;
			}
		},
	};
}
