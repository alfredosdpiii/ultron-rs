export {
	BRIDGE_CHANNEL,
	ERROR_MAX,
	ERRORS_MAX,
	ID_MAX,
	PRESENCE_MAX,
	RUN_CODE_MAX,
	RUN_VALUE_MAX,
	SEND_MAX,
	STATE_BYTES_MAX,
	STATE_OPS_MAX,
	WIDGET_BYTES_MAX,
	downloadName,
	withinSend,
	type ErrorKind,
	type ErrorReport,
	type FrameAnswer,
} from "@ultron/roam/v1";

import type { BRIDGE_CHANNEL, ErrorKind, ErrorReport, FrameAnswer } from "@ultron/roam/v1";

export const STATE_GLOBAL = "__piWidgetState" as const;
export const PRESENCE_MS = 100;

export type StoredWidgetError = {
	readonly kind: ErrorKind;
	readonly text: string;
	readonly reportedBy: string;
	readonly count: number;
	readonly firstSeenMs: number;
	readonly lastSeenMs: number;
};

export type StateDeltaOp =
	| { readonly op: "set"; readonly key: string; readonly value: unknown }
	| { readonly op: "delete"; readonly key: string }
	| { readonly op: "merge"; readonly values: Readonly<Record<string, unknown>> }
	| { readonly op: "increment"; readonly key: string; readonly delta: number };

export type WidgetState = {
	readonly value: Readonly<Record<string, unknown>>;
	readonly revision: number;
};

export type PresentPerson = {
	readonly frame: string;
	readonly principal: string;
	readonly name: string;
	readonly me: boolean;
	readonly since: number;
	readonly visible: boolean;
	readonly value: unknown;
};

export type WidgetFrameMessage =
	| { readonly kind: "error"; readonly report: ErrorReport }
	| { readonly kind: "ready" }
	| { readonly kind: "answer"; readonly answer: FrameAnswer }
	| { readonly kind: "send"; readonly id: string; readonly json: string }
	| { readonly kind: "change"; readonly id: string; readonly ops: readonly StateDeltaOp[] }
	| { readonly kind: "presence-set"; readonly json: string }
	| { readonly kind: "download"; readonly id: string; readonly file: Blob; readonly name: string };

export type DownloadAnswer =
	| { readonly ok: true; readonly saved: boolean }
	| { readonly ok: false; readonly error: string };

export type ViewMessage =
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "run"; readonly id: string; readonly code: string }
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "state-module"; readonly code: string }
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "presence"; readonly people: readonly PresentPerson[] }
	| ({ readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "state" } & WidgetState)
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "changed"; readonly id: string; readonly ok: true; readonly revision: number }
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "changed"; readonly id: string; readonly ok: false; readonly error: string }
	| ({ readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "downloaded"; readonly id: string } & DownloadAnswer)
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "sent"; readonly id: string; readonly ok: true }
	| { readonly channel: typeof BRIDGE_CHANNEL; readonly kind: "sent"; readonly id: string; readonly ok: false; readonly error: string };

export type DownloadPromptState = {
	readonly id: string;
	readonly name: string;
	readonly file: Blob;
	readonly bytes: number;
};

export type WidgetSummary = {
	readonly widgetId: string;
	readonly title: string;
	readonly latestVersion: number;
	readonly versions: readonly {
		readonly version: number;
		readonly sha256: string;
		readonly writtenAtMs: number;
		readonly bytes: number;
	}[];
	readonly revision: number;
};
