export const MAIN_BRANCH = "main" as const;
export const CHORD_SQLITE_SCHEMA_VERSION = 4 as const;
export const CHORD_MIGRATION_CHUNK_SIZE = 100 as const;
export const DURABLE_SQLITE_SCHEMA_VERSION = 3 as const;
export const MAX_SECRET_VALUE_BYTES = 64 * 1024;
export const MAX_SYMLINK_HOPS = 40 as const;
export const PRIVATE_DIR_MODE = 0o700 as const;
export const LINUX_SUN_PATH_MAX = 108 as const;
export const MACOS_SUN_PATH_MAX = 103 as const;

export const MANIFEST_BOUNDS = {
	file: 16_384,
	name: 128,
	title: 200,
	description: 600,
	version: 256,
} as const;

export type PluginOrigin = "earendil" | "installed" | "yours";
export type PluginDefault = "on" | "off";

export type PluginManifest = {
	readonly name: string;
	readonly version: string;
	readonly title: string;
	readonly description: string;
	readonly icon: string | null;
	readonly requires: readonly string[];
	readonly default: PluginDefault;
	readonly origin?: PluginOrigin;
};

export type CapabilityKind =
	| "state"
	| "method"
	| "event"
	| "keyed"
	| "query"
	| "ordered"
	| "cached"
	| "tick"
	| "route"
	| "registry";

export type CapabilityDescriptor = {
	readonly plugin: string;
	readonly contract: string;
	readonly version: number;
	readonly fingerprint: string;
	readonly kind: CapabilityKind;
	readonly member: string;
	readonly grant_tick?: string;
	readonly schema?: unknown;
};

export type CompatibilityChange = {
	readonly member: string;
	readonly side: "state" | "args" | "result" | "keyed" | "event";
};

export type CompatibilityVersion = {
	readonly version: number;
	readonly fingerprint: string;
	readonly changes: readonly CompatibilityChange[];
	readonly grants: readonly string[];
	readonly members: readonly string[];
};

export type CompatibilityHistory = {
	readonly contract: string;
	readonly current_version: number;
	readonly min_supported_version: number;
	readonly versions: readonly CompatibilityVersion[];
};

export type ChordStoreConfig = {
	readonly journal_mode: string;
	readonly synchronous: string;
	readonly wal_autocheckpoint: number;
	readonly schema_version: number;
	readonly migration_chunk_size: number;
	readonly checkpoint_truncate_on_close: boolean;
};

export type TaskSignalWait = { readonly signal: string; readonly key: string };

export type TaskState =
	| { readonly status: "pending" }
	| { readonly status: "running" }
	| { readonly status: "sleeping"; readonly checkpoint: unknown; readonly until?: number; readonly signals: readonly TaskSignalWait[] }
	| { readonly status: "completed"; readonly result: unknown }
	| { readonly status: "failed"; readonly error: unknown }
	| { readonly status: "aborted" };

export type SubmissionType = "user" | "steer" | "follow_up" | "continue";

export type CommitBatch = { readonly commands: readonly unknown[] };

export type CommitResult =
	| { readonly kind: "stored"; readonly stored: number }
	| { readonly kind: "refused"; readonly stored: number; readonly refused_message: string };

export type SessionMetadata = {
	readonly id: string;
	readonly created_at: number;
	readonly storage_version: number;
	readonly cwd: string;
	readonly modified_at: number;
	readonly parent_session_id: string | null;
	readonly backing_path: string | null;
};

export type StorageWriteOp =
	| { readonly InsertEntry: Record<string, unknown> }
	| { readonly InsertUsage: Record<string, unknown> }
	| { readonly SetValue: { readonly namespace: string; readonly key: string; readonly value: unknown } }
	| { readonly DeleteValue: { readonly namespace: string; readonly key: string } }
	| { readonly AppendList: { readonly namespace: string; readonly key: string; readonly value: unknown } }
	| { readonly DeleteList: { readonly namespace: string; readonly key: string } };

export type SessionLocator =
	| { readonly ById: string }
	| { readonly ByMetadata: SessionMetadata }
	| { readonly ByBackingPath: string };

export type SessionSummary = {
	readonly metadata: SessionMetadata;
	readonly name: string | null;
	readonly message_count: number;
	readonly first_message: string | null;
	readonly all_messages_text: string;
};

export type SessionForkOptions =
	| "Tree"
	| {
			readonly Branch: {
				readonly branch: string;
				readonly entry_id: string | null;
				readonly any_tree_entry: boolean;
				readonly before: boolean;
			};
	  };

export type TrustRole = "file" | "link" | "listing" | "traversed";

export type LocalSocketConfig = {
	readonly socket_path: string;
	readonly runtime_dir: string | null;
	readonly max_sun_path_bytes: number;
	readonly required_dir_mode: number;
};

export type ConfigTrustPolicy = {
	readonly trusted_owners: readonly number[];
	readonly max_symlink_hops: number;
	readonly allow_sticky_traversed: boolean;
	readonly allow_sticky_listing: boolean;
};

export type HttpAdmissionRequest = {
	readonly host_headers: readonly string[];
	readonly local_port: number;
	readonly origin_header: string | null;
	readonly is_chord_websocket: boolean;
	readonly forwarded_for: string | null;
	readonly local_is_loopback: boolean;
	readonly verified_relay: boolean;
};

export type HttpAdmissionDecision =
	| { readonly decision: "admit"; readonly host: string; readonly origin: string }
	| { readonly decision: "reject"; readonly status: number; readonly reason: string };

export type Role = "none" | "viewer" | "participant" | "editor" | "admin";
export type PluginRole = { readonly plugin: string; readonly name: string; readonly label: string };
export type DecidingRow = { readonly at: string; readonly party_key: string };
export type RoleAnswer = { readonly role: Role; readonly extras: readonly string[]; readonly decided?: DecidingRow };
export type AccessDecision =
	| { readonly decision: "allow"; readonly role: Role; readonly ticks: readonly string[]; readonly decided?: DecidingRow }
	| { readonly decision: "deny"; readonly reason: string };

export type Elevation = {
	readonly principal: string;
	readonly workspace: string;
	readonly at: string;
	readonly reason: string;
	readonly expires_at_ms: number;
};
export type StoredElevation = {
	readonly elevation: Elevation;
	readonly granted_at_ms: number;
	readonly archived_at_ms?: number;
};
export type AgentElevation = {
	readonly agent: string;
	readonly at: string;
	readonly granted_by: string;
	readonly granted_at_ms: number;
	readonly expires_at_ms: number;
};

export type MachinePlatform = "posix" | "windows";
export type MachineStatus = "online" | "offline" | "connecting" | "degraded";
export type MachineAccess = "none" | "read" | "use";
export type MachineDenial = { readonly text: string; readonly message_key: string };
export type MachineHost = {
	readonly id: string;
	readonly home: string;
	readonly hidden: readonly string[];
	readonly platform: MachinePlatform;
	readonly uploads: string;
	readonly supports_kept_terminals: boolean;
};
export type ForwardOpen = { readonly port: number; readonly name?: string; readonly public?: boolean; readonly opened_by: string };
export type ForwardPublic = { readonly forward: string; readonly public: boolean };

export type Sealed = {
	readonly vault: string;
	readonly fingerprint: string;
	readonly nonce: string;
	readonly ciphertext: string;
	readonly tag: string;
};

export type GuestStoreCallback =
	| { readonly method: "snapshot_get"; readonly table: string; readonly key: unknown }
	| { readonly method: "snapshot_page"; readonly table: string; readonly query_ast: unknown; readonly limit: number; readonly after?: string }
	| { readonly method: "tx_commit"; readonly base_seq: number; readonly ops: readonly unknown[] };

export interface BuiltInServerFacet {
	readonly manifest: PluginManifest;
}
export interface BuiltInWorkerFacet {
	readonly manifest: PluginManifest;
}
export interface ThirdPartyNodeHost {
	readonly scopeAdapterVersion: number;
}
export interface AccessHandle {
	roleAt(principal: string, workspace: string, target: string): RoleAnswer;
}
export interface Machine {
	readonly id: string;
	readonly platform: MachinePlatform;
	readonly status: MachineStatus;
}
export interface MachineConnector {
	readonly kind: string;
}
export interface PortCarrier {
	readonly kind: string;
}
export type ForwardCarrier = PortCarrier;
export interface SecretVault {
	fingerprint(): string;
}
