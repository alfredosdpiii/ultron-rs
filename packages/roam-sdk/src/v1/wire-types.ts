export const PROTOCOL_VERSION = 6 as const;
export const MAX_SAFE_JS_INT = Number.MAX_SAFE_INTEGER;

export const FLAG_ORIGIN = 0x80;
export const FLAG_TRACE = 0x40;
export const FLAG_OLD_OR_EVENT_ACK = 0x20;
export const KIND_MASK = ~(FLAG_ORIGIN | FLAG_TRACE | FLAG_OLD_OR_EVENT_ACK) & 0xff;

export const HOLD_FLAG_PRINCIPAL = 1;
export const HOLD_FLAG_INCARNATION = 2;
export const HOLD_FLAG_CHAIN = 4;
export const HOLD_FLAG_LIMIT = 8;
export const HOLD_FLAG_FOLLOWS = 16;
export const HOLD_FLAG_REBIND = 32;
export const HOLD_FLAGS_ALL =
	HOLD_FLAG_PRINCIPAL |
	HOLD_FLAG_INCARNATION |
	HOLD_FLAG_CHAIN |
	HOLD_FLAG_LIMIT |
	HOLD_FLAG_FOLLOWS |
	HOLD_FLAG_REBIND;

export const PAYLOAD_PRESENT = 1;
export const PAYLOAD_SEGMENTS = 2;

export const NAME_LENGTH = 256;
export const CARRIER_MAX_KEYS = 8;
export const CARRIER_MAX_LEN = 256;
export const CHAIN_MAX = 32;
export const RETRY_HOPS_MAX = 16;
export const COMPRESS_ABOVE_BYTES = 16 * 1024;
export const DEFAULT_PART_WIRE_LIMIT = 16 * 1024 * 1024;
export const DEFAULT_PART_DECODED_LIMIT = 64 * 1024 * 1024;

export const CAUSE_KINDS = ["transient", "broken", "waiting", "denied"] as const;
export type CauseKind = (typeof CAUSE_KINDS)[number];

export const CHORD_ERROR_REASONS = {
	invalid: ["args", "params", "member", "host_address", "reentrant", "read_after_bulk", "cycle"],
	contract_mismatch: ["updating"],
	forbidden: ["revoked"],
	gone: [],
	not_ready: [],
	released: ["ended", "closed", "settled", "version", "discarded"],
	too_large: ["part"],
	unavailable: ["locked", "park_timeout", "busy", "storage_failed", "undeclared", "version", "reload_cycle"],
	aborted: [],
} as const;

export type ChordErrorCode = keyof typeof CHORD_ERROR_REASONS;
export type ChordErrorReason<C extends ChordErrorCode = ChordErrorCode> = (typeof CHORD_ERROR_REASONS)[C][number];

export type ChordErrorJson = {
	readonly code: ChordErrorCode;
	readonly reason?: ChordErrorReason;
	readonly message: string;
	readonly details?: unknown;
};

export type WireError =
	| { readonly kind: "chord"; readonly error: ChordErrorJson }
	| { readonly kind: "plugin"; readonly code: string; readonly message: string; readonly details?: unknown };

export type WireCodecErrorJson = {
	readonly code: ChordErrorCode;
	readonly reason?: ChordErrorReason;
	readonly kind: string;
	readonly message: string;
};

export class WireCodecError extends Error {
	readonly code: ChordErrorCode;
	readonly reason: ChordErrorReason | undefined;
	readonly kind: string;

	constructor(code: ChordErrorCode, reason: ChordErrorReason | undefined, kind: string, message: string) {
		super(message);
		this.name = "WireCodecError";
		this.code = code;
		this.reason = reason;
		this.kind = kind;
	}

	toJSON(): WireCodecErrorJson {
		return this.reason === undefined
			? { code: this.code, kind: this.kind, message: this.message }
			: { code: this.code, reason: this.reason, kind: this.kind, message: this.message };
	}
}

export type WirePart =
	| { readonly codec: "plain"; readonly bytes: Uint8Array }
	| { readonly codec: "deflated"; readonly bytes: Uint8Array };

export type FollowSet = { readonly members: readonly number[]; readonly n: number };
export type FreshMember = { readonly member: number; readonly n: number };
export type WireAddress = { readonly kind: string; readonly params: unknown };
export type FailedMember = { readonly member: number; readonly error: WireError };
export type BoundMember = { readonly member: number; readonly value: WirePart };
export type BoundEntry = {
	readonly hold: number;
	readonly granted: readonly number[];
	readonly members: readonly BoundMember[];
	readonly failed: readonly FailedMember[];
	readonly follows?: number;
};
export type StateMember = { readonly member: number; readonly ops: WirePart };
export type StateEntry = {
	readonly hold: number;
	readonly members: readonly StateMember[];
	readonly failed: readonly FailedMember[];
	readonly retired: readonly number[];
	readonly fresh: readonly FreshMember[];
};
export type FailureCause = { readonly kind: CauseKind; readonly error: WireError };
export type EventEntry = { readonly hold: number; readonly member: number; readonly at: number; readonly value: WirePart };
export type TraceCarrier = Readonly<Record<string, string>>;

export type HelloMessage = { readonly kind: "hello"; readonly protocol: number; readonly incarnation: string; readonly calls?: number };
export type HoldMessage = {
	readonly kind: "hold";
	readonly hold: number;
	readonly type: string;
	readonly version: number;
	readonly fingerprint: string;
	readonly params: WirePart;
	readonly address: WireAddress;
	readonly principal?: Record<string, unknown>;
	readonly incarnation?: string;
	readonly chain?: readonly string[];
	readonly limit?: number;
	readonly follows?: FollowSet;
	readonly rebind?: boolean;
};
export type CallMessage = {
	readonly kind: "call";
	readonly call: number;
	readonly hold: number;
	readonly method: number;
	readonly args?: WirePart;
	readonly segments?: readonly Uint8Array[];
	readonly old?: boolean;
};
export type ResultMessage = {
	readonly kind: "result";
	readonly call: number;
	readonly value?: WirePart;
	readonly segments?: readonly Uint8Array[];
};

export type ChordMessage =
	| HelloMessage
	| HoldMessage
	| { readonly kind: "release"; readonly hold: number }
	| CallMessage
	| { readonly kind: "abort"; readonly call: number }
	| { readonly kind: "bound"; readonly holds: readonly BoundEntry[] }
	| { readonly kind: "state"; readonly holds: readonly StateEntry[] }
	| { readonly kind: "failed"; readonly hold: number; readonly cause: FailureCause; readonly retryIn?: number }
	| ResultMessage
	| { readonly kind: "error"; readonly call: number; readonly error: WireError }
	| { readonly kind: "gone"; readonly hold: number; readonly error: WireError }
	| { readonly kind: "retry"; readonly hold: number; readonly hops: number }
	| { readonly kind: "loading"; readonly hold: number }
	| { readonly kind: "ack"; readonly events?: number }
	| { readonly kind: "closed" }
	| { readonly kind: "ping" }
	| { readonly kind: "pong" }
	| { readonly kind: "revoke"; readonly revocation: unknown }
	| { readonly kind: "event"; readonly events: readonly EventEntry[] }
	| { readonly kind: "follow"; readonly hold: number; readonly members: readonly number[]; readonly n: number }
	| { readonly kind: "principal"; readonly holds: readonly number[]; readonly principal: Record<string, unknown> };

export type ChordFrame = {
	readonly origin?: number;
	readonly trace?: TraceCarrier;
	readonly message: ChordMessage;
};
