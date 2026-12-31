import { Button } from "@base-ui/react/button";
import { type ReactNode, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { useI18n } from "../i18n_hook/index.ts";
import { checkProtectedControl } from "../dialogs/model.ts";
import { type ShareRole, apiRequest } from "../frame/model.ts";
import {
	type SanitizedShareView,
	type ShareState,
	copyInviteLink,
	reconcileBackNavigation,
	sanitizeShareView,
} from "./model.ts";

export function ShareView({
	objectId,
	onNavigate,
}: {
	readonly objectId: string;
	readonly onNavigate: (href: string) => void;
}): ReactNode {
	const [view, setView] = useState<SanitizedShareView | null>(null);
	const t = useI18n();
	const [loading, setLoading] = useState(true);
	const [error, setError] = useState<string | null>(null);
	const [notice, setNotice] = useState<string | null>(null);

	const [groupName, setGroupName] = useState("");
	const [memberGroupId, setMemberGroupId] = useState("");
	const [memberPersonId, setMemberPersonId] = useState("");
	const [grantTargetKind, setGrantTargetKind] = useState<"person" | "group">("group");
	const [grantTargetId, setGrantTargetId] = useState("");
	const [grantRole, setGrantRole] = useState<ShareRole>("viewer");
	const [overrideKey, setOverrideKey] = useState("theme");
	const [overrideVal, setOverrideVal] = useState("dark");
	const [overrideDisabled, setOverrideDisabled] = useState(false);
	const [inviteRole, setInviteRole] = useState<ShareRole>("viewer");
	const [lastInviteUrl, setLastInviteUrl] = useState<string | null>(null);
	const [requestNote, setRequestNote] = useState("");

	const refresh = async (): Promise<void> => {
		const res = await apiRequest<ShareState>(
			"GET",
			`/_ultron-roam/share/state?objectId=${encodeURIComponent(objectId)}`,
		);
		if (!res.ok) {
			setView((prev) => reconcileBackNavigation(prev, null, res.message));
			setError(null);
			setLoading(false);
			return;
		}
		const sanitized = sanitizeShareView(res.data);
		setView(sanitized);
		if (sanitized.access === "granted") {
			if (!memberGroupId && sanitized.state.groups.length > 0) {
				setMemberGroupId(sanitized.state.groups[0]?.id ?? "");
			}
			if (!grantTargetId && sanitized.state.groups.length > 0) {
				setGrantTargetId(sanitized.state.groups[0]?.id ?? "");
			}
		}
		setLoading(false);
	};

	useMountEffect(() => {
		void refresh();
		const onPop = (): void => {
			setView(null);
			void refresh();
		};
		const onFocus = (): void => {
			void refresh();
		};
		globalThis.addEventListener?.("popstate", onPop);
		globalThis.addEventListener?.("focus", onFocus);
		return () => {
			globalThis.removeEventListener?.("popstate", onPop);
			globalThis.removeEventListener?.("focus", onFocus);
		};
	});

	const grantElevation = async (): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/things-admin/elevation/grant", { ttlMs: 300000 });
		if (res.ok) {
			setNotice("Elevation unlocked.");
			setError(null);
			await refresh();
		} else {
			setError(res.message);
		}
	};

	const createGroup = async (): Promise<void> => {
		const res = await apiRequest<{ readonly id: string }>("POST", "/_ultron-roam/share/groups", { name: groupName });
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setGroupName("");
		setMemberGroupId(res.data.id);
		setGrantTargetKind("group");
		setGrantTargetId(res.data.id);
		setNotice(`Created group ${res.data.id}.`);
		setError(null);
		await refresh();
	};

	const setGroupMembership = async (add: boolean): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/share/groups/members", {
			groupId: memberGroupId,
			personId: memberPersonId,
			add,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(add ? "Added member to group." : "Removed member from group.");
		setError(null);
		await refresh();
	};

	const submitGrant = async (): Promise<void> => {
		if (!view || view.access !== "granted") return;
		const res = await apiRequest("POST", "/_ultron-roam/share/grants", {
			objectId,
			targetKind: grantTargetKind,
			targetId: grantTargetId,
			role: grantRole,
			expectedAccessVersion: view.state.accessVersion,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(`Granted ${grantRole} to ${grantTargetKind}:${grantTargetId}.`);
		setError(null);
		await refresh();
	};

	const revokeGrant = async (targetKind: "person" | "group", targetId: string): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/share/grants/revoke", {
			objectId,
			targetKind,
			targetId,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(`Revoked ${targetKind}:${targetId}.`);
		setError(null);
		await refresh();
	};

	const applyOverride = async (): Promise<void> => {
		if (!view || view.access !== "granted") return;
		if (overrideDisabled) {
			const elev = checkProtectedControl(view.state.elevation, Date.now());
			if (!elev.allowed) {
				setError(elev.reason ?? "Elevation required");
				return;
			}
		}
		const res = await apiRequest("POST", "/_ultron-roam/share/override", {
			objectId,
			key: overrideKey,
			value: overrideVal,
			disabled: overrideDisabled,
			locked: false,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(`Updated setting ${overrideKey}.`);
		setError(null);
		await refresh();
	};

	const togglePrivate = async (nextPrivate: boolean): Promise<void> => {
		if (!view || view.access !== "granted") return;
		const elev = checkProtectedControl(view.state.elevation, Date.now());
		if (!elev.allowed) {
			setError(elev.reason ?? "Elevation required");
			return;
		}
		const res = await apiRequest("POST", "/_ultron-roam/share/private", {
			objectId,
			isPrivate: nextPrivate,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(nextPrivate ? "Private child visibility cutoff enabled." : "Private visibility disabled.");
		setError(null);
		await refresh();
	};

	const mintInvite = async (): Promise<void> => {
		const res = await apiRequest<{ readonly url: string }>("POST", "/_ultron-roam/share/invites", {
			objectId,
			role: inviteRole,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setLastInviteUrl(res.data.url);
		const copyRes = await copyInviteLink(res.data.url, globalThis.navigator?.clipboard);
		setNotice(copyRes.copied ? "Invite link minted and copied." : "Invite link minted (ready to copy).");
		setError(null);
		await refresh();
	};

	const submitAccessRequest = async (): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/share/requests", {
			action: "request",
			objectId,
			role: "viewer",
			note: requestNote,
		});
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setRequestNote("");
		setNotice("Access request submitted.");
		setError(null);
	};

	const resolveRequest = async (requestId: string, action: "approve" | "deny"): Promise<void> => {
		const res = await apiRequest("POST", "/_ultron-roam/share/requests", { action, requestId });
		if (!res.ok) {
			setError(res.message);
			return;
		}
		setNotice(`Request ${action}d.`);
		setError(null);
		await refresh();
	};

	if (loading) {
		return (
			<section className="roam-card" data-testid="share-loading">
				<p>{t("pi.share.checkingPermissions")}</p>
			</section>
		);
	}

	if (!view || view.access === "denied") {
		return (
			<section className="roam-card" data-testid="share-access-denied">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{t("pi.share.accessDenied")}
				</h1>
				<p data-testid="share-denied-reason">{view?.reason ?? t("pi.share.defaultDeniedReason")}</p>
				<div className="roam-admin-stack">
					<input
						className="roam-files-input"
						data-testid="access-request-note"
						placeholder={t("pi.share.requestAccessNote")}
						value={requestNote}
						onChange={(e) => setRequestNote(e.target.value)}
					/>
					<div className="roam-actions">
						<Button className="roam-btn roam-btn-primary" data-testid="request-access-btn" onClick={() => void submitAccessRequest()}>
							{t("pi.share.requestAccess")}
						</Button>
						<Button className="roam-btn" data-testid="share-return-home-btn" onClick={() => onNavigate("/")}>
							{t("pi.share.returnHome")}
						</Button>
					</div>
				</div>
				{notice ? <p data-testid="share-notice">{notice}</p> : null}
			</section>
		);
	}

	const st = view.state;
	const isAdmin = st.effectiveRole === "admin";

	return (
		<section className="roam-card" data-testid="share-view" data-object-id={st.object.id} data-effective-role={st.effectiveRole}>
			<div className="roam-palette-header">
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					Share · {st.object.name}
				</h1>
				<div className="roam-keys-toolbar">
					<span className="roam-kbd" data-testid="share-effective-role">
						role: {st.effectiveRole}
					</span>
					<Button className="roam-btn" data-testid="share-refresh-btn" onClick={() => void refresh()}>
						Refresh
					</Button>
					{isAdmin ? (
						<Button className="roam-btn" data-testid="share-elevate-btn" onClick={() => void grantElevation()}>
							{st.elevation.active ? "Elevated" : "Unlock elevation"}
						</Button>
					) : null}
				</div>
			</div>

			{error ? (
				<div className="roam-inline-error" role="alert" data-testid="share-error">
					{error}
				</div>
			) : null}
			{notice ? (
				<p className="roam-action-readout" data-testid="share-notice">
					{notice}
				</p>
			) : null}

			<div className="roam-card" data-testid="share-private-detail">
				<strong>Object detail</strong>
				<p data-testid="share-private-note">{view.privateNote}</p>
				<p data-testid="share-visible-actions">
					Allowed actions: <code>{view.visibleActions.join(", ")}</code>
				</p>
				<p data-testid="share-private-flag">
					Private child cutoff: <strong>{st.object.isPrivate ? "Private" : "Inherited"}</strong>
				</p>
			</div>

			<div className="roam-card" data-testid="share-settings-section">
				<strong>Effective settings</strong>
				<ul className="roam-admin-list">
					{st.effectiveSettings.map((s) => (
						<li key={s.key} className="roam-keys-row" data-testid={`effective-setting-${s.key}`}>
							<span>
								<code>{s.key}</code> = <strong>{s.value}</strong>
							</span>
							<span className="roam-kbd">
								{s.disabled ? "disabled" : s.overridden ? "overridden" : s.inherited ? "inherited" : "local"}
							</span>
						</li>
					))}
				</ul>
				{isAdmin ? (
					<div className="roam-files-toolbar">
						<input
							className="roam-files-input"
							data-testid="override-key-input"
							value={overrideKey}
							onChange={(e) => setOverrideKey(e.target.value)}
							placeholder="Setting key"
						/>
						<input
							className="roam-files-input"
							data-testid="override-val-input"
							value={overrideVal}
							onChange={(e) => setOverrideVal(e.target.value)}
							placeholder="Override value"
						/>
						<label className="roam-files-checkbox">
							<input
								type="checkbox"
								data-testid="override-disabled-checkbox"
								checked={overrideDisabled}
								onChange={(e) => setOverrideDisabled(e.target.checked)}
							/>
							Disable inherited
						</label>
						<Button className="roam-btn" data-testid="override-submit-btn" onClick={() => void applyOverride()}>
							Apply override
						</Button>
						<Button
							className="roam-btn"
							data-testid="toggle-private-btn"
							onClick={() => void togglePrivate(!st.object.isPrivate)}
						>
							{st.object.isPrivate ? "Allow inheritance" : "Make child private"}
						</Button>
					</div>
				) : null}
			</div>

			{isAdmin ? (
				<div className="roam-files-layout" data-testid="share-admin-controls">
					<div className="roam-files-list-pane">
						<strong>Groups &amp; Membership</strong>
						<div className="roam-files-toolbar">
							<input
								className="roam-files-input"
								data-testid="group-name-input"
								placeholder="New group name"
								value={groupName}
								onChange={(e) => setGroupName(e.target.value)}
							/>
							<Button className="roam-btn" data-testid="create-group-btn" onClick={() => void createGroup()}>
								Add group
							</Button>
						</div>
						<div className="roam-files-toolbar">
							<select
								className="roam-files-select"
								data-testid="group-select"
								value={memberGroupId}
								onChange={(e) => setMemberGroupId(e.target.value)}
							>
								<option value="">Select group</option>
								{st.groups.map((g) => (
									<option key={g.id} value={g.id}>
										{g.name} ({g.memberIds.length})
									</option>
								))}
							</select>
							<input
								className="roam-files-input"
								data-testid="group-member-person-input"
								placeholder="Person ID"
								value={memberPersonId}
								onChange={(e) => setMemberPersonId(e.target.value)}
							/>
							<Button className="roam-btn" data-testid="group-add-member-btn" onClick={() => void setGroupMembership(true)}>
								Add member
							</Button>
							<Button className="roam-btn" data-testid="group-remove-member-btn" onClick={() => void setGroupMembership(false)}>
								Remove member
							</Button>
						</div>

						<strong>Direct &amp; Group Grants</strong>
						<div className="roam-files-toolbar">
							<select
								className="roam-files-select"
								data-testid="grant-target-kind"
								value={grantTargetKind}
								onChange={(e) => setGrantTargetKind(e.target.value === "person" ? "person" : "group")}
							>
								<option value="group">Group</option>
								<option value="person">Person</option>
							</select>
							<input
								className="roam-files-input"
								data-testid="grant-target-id"
								placeholder="Target ID"
								value={grantTargetId}
								onChange={(e) => setGrantTargetId(e.target.value)}
							/>
							<select
								className="roam-files-select"
								data-testid="grant-role-select"
								value={grantRole}
								onChange={(e) => setGrantRole(e.target.value as ShareRole)}
							>
								<option value="viewer">Viewer</option>
								<option value="editor">Editor</option>
								<option value="admin">Admin</option>
							</select>
							<Button className="roam-btn roam-btn-primary" data-testid="grant-submit-btn" onClick={() => void submitGrant()}>
								Grant role
							</Button>
						</div>
						<ul className="roam-admin-list" data-testid="share-grants-list">
							{st.grants.map((g) => (
								<li key={`${g.target.kind}:${g.target.id}`} className="roam-keys-row">
									<span>
										{g.target.kind}:{g.target.id} → <strong>{g.role}</strong>
									</span>
									<Button
										className="roam-btn"
										data-testid={`revoke-grant-${g.target.kind}-${g.target.id}`}
										onClick={() => void revokeGrant(g.target.kind, g.target.id)}
									>
										Revoke
									</Button>
								</li>
							))}
						</ul>
					</div>

					<div className="roam-files-preview-pane">
						<strong>Invite Links &amp; Access Requests</strong>
						<div className="roam-files-toolbar">
							<select
								className="roam-files-select"
								data-testid="invite-role-select"
								value={inviteRole}
								onChange={(e) => setInviteRole(e.target.value as ShareRole)}
							>
								<option value="viewer">Viewer</option>
								<option value="editor">Editor</option>
							</select>
							<Button className="roam-btn roam-btn-primary" data-testid="mint-invite-btn" onClick={() => void mintInvite()}>
								Create &amp; copy invite
							</Button>
						</div>
						{lastInviteUrl ? (
							<input
								className="roam-files-input"
								data-testid="invite-url-output"
								readOnly
								value={lastInviteUrl}
							/>
						) : null}

						<ul className="roam-admin-list" data-testid="share-requests-list">
							{st.requests.map((r) => (
								<li key={r.id} className="roam-keys-row">
									<span>
										{r.requesterName} ({r.requestedRole}) · {r.status}
									</span>
									{r.status === "pending" ? (
										<div className="roam-keys-controls">
											<Button className="roam-btn" onClick={() => void resolveRequest(r.id, "approve")}>
												Approve
											</Button>
											<Button className="roam-btn" onClick={() => void resolveRequest(r.id, "deny")}>
												Deny
											</Button>
										</div>
									) : null}
								</li>
							))}
						</ul>
					</div>
				</div>
			) : null}
		</section>
	);
}
