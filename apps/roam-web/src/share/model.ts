import type {
	EffectiveSetting,
	ElevationStatus,
	GroupRecord,
	MemberRecord,
	ObjectSummary,
	ShareRole,
} from "../frame/model.ts";

export type GrantTarget =
	| { readonly kind: "person"; readonly id: string }
	| { readonly kind: "group"; readonly id: string };

export type RoleGrant = {
	readonly objectId: string;
	readonly target: GrantTarget;
	readonly role: ShareRole;
	readonly grantedBy: string;
	readonly updatedAtMs: number;
};

export type AccessRequest = {
	readonly id: string;
	readonly objectId: string;
	readonly requesterId: string;
	readonly requesterName: string;
	readonly requestedRole: ShareRole;
	readonly note: string;
	readonly status: "pending" | "approved" | "denied";
	readonly createdAtMs: number;
};

export type ShareInvite = {
	readonly inviteId: string;
	readonly objectId: string;
	readonly role: ShareRole;
	readonly url: string;
	readonly expiresAtMs: number;
	readonly createdBy: string;
};

export type ShareState = {
	readonly object: ObjectSummary;
	readonly privateNote: string;
	readonly effectiveRole: ShareRole;
	readonly visibleActions: readonly string[];
	readonly effectiveSettings: readonly EffectiveSetting[];
	readonly grants: readonly RoleGrant[];
	readonly groups: readonly GroupRecord[];
	readonly members: readonly MemberRecord[];
	readonly requests: readonly AccessRequest[];
	readonly invites: readonly ShareInvite[];
	readonly accessVersion: number;
	readonly revision: number;
	readonly elevation: ElevationStatus;
};

export function allowedActionsForRole(role: ShareRole): readonly string[] {
	switch (role) {
		case "none":
			return [];
		case "viewer":
			return ["read"];
		case "editor":
			return ["read", "edit", "add", "move", "reorder"];
		case "admin":
			return ["read", "edit", "add", "move", "reorder", "share", "override", "private", "archive"];
	}
}

export type SanitizedShareView =
	| {
			readonly access: "denied";
			readonly reason: string;
			readonly visibleActions: readonly [];
			readonly privateNote: null;
			readonly grants: readonly [];
			readonly invites: readonly [];
	  }
	| {
			readonly access: "granted";
			readonly state: ShareState;
			readonly visibleActions: readonly string[];
			readonly privateNote: string;
	  };

export function sanitizeShareView(state: ShareState | null, deniedReason = "Access revoked or unavailable"): SanitizedShareView {
	if (!state || state.effectiveRole === "none") {
		return {
			access: "denied",
			reason: deniedReason,
			visibleActions: [],
			privateNote: null,
			grants: [],
			invites: [],
		};
	}
	const allowed = new Set(allowedActionsForRole(state.effectiveRole));
	const safeActions = state.visibleActions.filter((a) => allowed.has(a));
	return {
		access: "granted",
		state: {
			...state,
			visibleActions: safeActions,
			grants: state.effectiveRole === "admin" ? state.grants : [],
			invites: state.effectiveRole === "admin" ? state.invites : [],
		},
		visibleActions: safeActions,
		privateNote: state.privateNote,
	};
}

export function reconcileBackNavigation(
	_previousCached: SanitizedShareView | null,
	liveState: ShareState | null,
	deniedReason = "Access revoked — private details cleared",
): SanitizedShareView {
	return sanitizeShareView(liveState, deniedReason);
}

export function canCommitDialog(openAccessVersion: number, currentAccessVersion: number): boolean {
	return openAccessVersion === currentAccessVersion;
}

export type ClipboardLike = {
	readonly writeText: (text: string) => Promise<void>;
};

export async function copyInviteLink(
	url: string,
	clipboard?: ClipboardLike | null,
): Promise<{ readonly copied: boolean; readonly fallbackText: string }> {
	if (clipboard?.writeText) {
		try {
			await clipboard.writeText(url);
			return { copied: true, fallbackText: url };
		} catch {
			return { copied: false, fallbackText: url };
		}
	}
	return { copied: false, fallbackText: url };
}
