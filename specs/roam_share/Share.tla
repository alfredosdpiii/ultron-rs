------------------------------ MODULE Share ------------------------------
EXTENDS Naturals

CONSTANTS
    SHOW_FORBIDDEN_ACTION,
    KEEP_STALE_PRIVATE_ON_BACK,
    SKIP_ELEVATION_CHECK,
    ALLOW_STALE_DIALOG_COMMIT

VARIABLES
    direct_role,
    group_member,
    group_role,
    child_private,
    access_version,
    clock,
    elevated_until,
    view_open,
    history_had_private,
    private_detail_shown,
    visible_actions,
    dialog_open,
    dialog_version,
    protected_mutation_without_elevation,
    stale_dialog_committed

vars == <<
    direct_role, group_member, group_role, child_private, access_version,
    clock, elevated_until, view_open, history_had_private,
    private_detail_shown, visible_actions, dialog_open, dialog_version,
    protected_mutation_without_elevation, stale_dialog_committed
>>

Roles == {"none", "viewer", "editor", "admin"}
AllActions == {"read", "edit", "share", "archive"}

RoleRank(r) ==
    CASE r = "none"   -> 0
      [] r = "viewer" -> 1
      [] r = "editor" -> 2
      [] r = "admin"  -> 3

MaxRole(a, b) == IF RoleRank(a) >= RoleRank(b) THEN a ELSE b

EffectiveRole ==
    IF child_private THEN
        direct_role
    ELSE IF group_member THEN
        MaxRole(direct_role, group_role)
    ELSE
        direct_role

AllowedActions(r) ==
    CASE r = "none"   -> {}
      [] r = "viewer" -> {"read"}
      [] r = "editor" -> {"read", "edit"}
      [] r = "admin"  -> {"read", "edit", "share", "archive"}

ElevationActive == clock < elevated_until

Init ==
    /\ direct_role = "none"
    /\ group_member = FALSE
    /\ group_role = "none"
    /\ child_private = FALSE
    /\ access_version = 0
    /\ clock = 0
    /\ elevated_until = 0
    /\ view_open = FALSE
    /\ history_had_private = FALSE
    /\ private_detail_shown = FALSE
    /\ visible_actions = {}
    /\ dialog_open = FALSE
    /\ dialog_version = 0
    /\ protected_mutation_without_elevation = FALSE
    /\ stale_dialog_committed = FALSE

SyncView(next_eff) ==
    /\ visible_actions' = IF view_open THEN AllowedActions(next_eff) ELSE {}
    /\ private_detail_shown' = IF view_open /\ next_eff # "none" THEN TRUE ELSE FALSE

GrantDirect(r) ==
    /\ r \in Roles
    /\ r # direct_role
    /\ access_version < 4
    /\ direct_role' = r
    /\ access_version' = access_version + 1
    /\ LET next_eff == IF child_private THEN r ELSE IF group_member THEN MaxRole(r, group_role) ELSE r
       IN SyncView(next_eff)
    /\ UNCHANGED <<group_member, group_role, child_private, clock, elevated_until,
                   view_open, history_had_private, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

ToggleGroupMember ==
    /\ access_version < 4
    /\ group_member' = ~group_member
    /\ access_version' = access_version + 1
    /\ LET next_eff == IF child_private THEN direct_role ELSE IF ~group_member THEN MaxRole(direct_role, group_role) ELSE direct_role
       IN SyncView(next_eff)
    /\ UNCHANGED <<direct_role, group_role, child_private, clock, elevated_until,
                   view_open, history_had_private, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

SetGroupRole(r) ==
    /\ r \in {"none", "viewer", "editor"}
    /\ r # group_role
    /\ access_version < 4
    /\ group_role' = r
    /\ access_version' = access_version + 1
    /\ LET next_eff == IF child_private THEN direct_role ELSE IF group_member THEN MaxRole(direct_role, r) ELSE direct_role
       IN SyncView(next_eff)
    /\ UNCHANGED <<direct_role, group_member, child_private, clock, elevated_until,
                   view_open, history_had_private, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

ToggleChildPrivate ==
    /\ access_version < 4
    /\ child_private' = ~child_private
    /\ access_version' = access_version + 1
    /\ LET next_eff == IF ~child_private THEN direct_role ELSE IF group_member THEN MaxRole(direct_role, group_role) ELSE direct_role
       IN SyncView(next_eff)
    /\ UNCHANGED <<direct_role, group_member, group_role, clock, elevated_until,
                   view_open, history_had_private, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

OpenView ==
    /\ ~view_open
    /\ EffectiveRole # "none"
    /\ view_open' = TRUE
    /\ history_had_private' = TRUE
    /\ private_detail_shown' = TRUE
    /\ visible_actions' = IF SHOW_FORBIDDEN_ACTION THEN AllActions ELSE AllowedActions(EffectiveRole)
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, elevated_until, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

NavigateBack ==
    /\ history_had_private
    /\ view_open' = (EffectiveRole # "none")
    /\ private_detail_shown' = IF KEEP_STALE_PRIVATE_ON_BACK THEN TRUE ELSE (EffectiveRole # "none")
    /\ visible_actions' = IF EffectiveRole # "none" THEN AllowedActions(EffectiveRole) ELSE {}
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, elevated_until, history_had_private, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

GrantElevation ==
    /\ clock < 3
    /\ elevated_until' = clock + 2
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, view_open, history_had_private, private_detail_shown,
                   visible_actions, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

TickClock ==
    /\ clock < 3
    /\ clock' = clock + 1
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   elevated_until, view_open, history_had_private, private_detail_shown,
                   visible_actions, dialog_open, dialog_version,
                   protected_mutation_without_elevation, stale_dialog_committed>>

OpenDialog ==
    /\ view_open
    /\ ~dialog_open
    /\ EffectiveRole \in {"editor", "admin"}
    /\ dialog_open' = TRUE
    /\ dialog_version' = access_version
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, elevated_until, view_open, history_had_private,
                   private_detail_shown, visible_actions,
                   protected_mutation_without_elevation, stale_dialog_committed>>

CommitDialog ==
    /\ dialog_open
    /\ IF dialog_version = access_version THEN
           /\ dialog_open' = FALSE
           /\ stale_dialog_committed' = stale_dialog_committed
       ELSE IF ALLOW_STALE_DIALOG_COMMIT THEN
           /\ dialog_open' = FALSE
           /\ stale_dialog_committed' = TRUE
       ELSE
           /\ dialog_open' = FALSE
           /\ stale_dialog_committed' = stale_dialog_committed
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, elevated_until, view_open, history_had_private,
                   private_detail_shown, visible_actions, dialog_version,
                   protected_mutation_without_elevation>>

ProtectedMutation ==
    /\ EffectiveRole = "admin"
    /\ IF ElevationActive THEN
           protected_mutation_without_elevation' = protected_mutation_without_elevation
       ELSE IF SKIP_ELEVATION_CHECK THEN
           protected_mutation_without_elevation' = TRUE
       ELSE
           UNCHANGED protected_mutation_without_elevation
    /\ UNCHANGED <<direct_role, group_member, group_role, child_private, access_version,
                   clock, elevated_until, view_open, history_had_private,
                   private_detail_shown, visible_actions, dialog_open, dialog_version,
                   stale_dialog_committed>>

Next ==
    \/ \E r \in Roles : GrantDirect(r)
    \/ ToggleGroupMember
    \/ \E r \in {"none", "viewer", "editor"} : SetGroupRole(r)
    \/ ToggleChildPrivate
    \/ OpenView
    \/ NavigateBack
    \/ GrantElevation
    \/ TickClock
    \/ OpenDialog
    \/ CommitDialog
    \/ ProtectedMutation

Spec == Init /\ [][Next]_vars

InvNoForbiddenActionVisible ==
    visible_actions \subseteq AllowedActions(EffectiveRole)

InvRevokedParticipantNoPrivateDetail ==
    EffectiveRole = "none" => ~private_detail_shown

InvElevationRequiredForProtectedMutation ==
    ~protected_mutation_without_elevation

InvNoStaleDialogCommit ==
    ~stale_dialog_committed

=============================================================================
