---- MODULE Access ----
EXTENDS Naturals, Sequences

\* Formal model of PR-11 Ultron Roam access control:
\*   - Two-pass role_at (Pass 1 Admin/Elevation passes None & Private with zero extras;
\*     Pass 2 stops at first Private boundary)
\*   - thing_rung (direct thing row uncapped, thing_none blocks from all sides,
\*     opened from below capped at Participant)
\*   - SessionAgent ceiling (Editor in own session S, <= Participant on inherited T at P
\*     unless granted an explicit row on T or an elevation)
\*   - Atomic closeOutside (outside agent elevation/role flips S Private in same commit)
\*     and openRefusal (refuses un-privatizing S while outside agent elevation/role exists)
\*   - Revoke-before-publish (unauthorized readers are removed before any payload publishes)

CONSTANTS
    SKIP_AGENT_CAP,
    SKIP_CLOSE_OUTSIDE,
    SKIP_OPEN_REFUSAL,
    SKIP_PRIVATE_STOP,
    SKIP_THING_NONE,
    LEAK_EXTRAS_UNDER_ELEV,
    PUBLISH_BEFORE_REVOKE

VARIABLES
    priv,
    roleRow,
    rowExtras,
    elev,
    subs,
    leakedPayload

vars == <<priv, roleRow, rowExtras, elev, subs, leakedPayload>>

Places == {"Pi", "P", "S"}
Targets == {"Pi", "P", "S", "T"}
Parties == {"owner", "part", "agentS"}

Rank(r) ==
    CASE r = "none"        -> 0
      [] r = "viewer"      -> 1
      [] r = "participant" -> 2
      [] r = "editor"      -> 3
      [] r = "admin"       -> 4
      [] OTHER             -> 0

HigherRole(a, b) == IF Rank(a) >= Rank(b) THEN a ELSE b
LowerRole(a, b)  == IF Rank(a) <= Rank(b) THEN a ELSE b

\* Walks from each place up to Pi.
WalkOf(at) ==
    CASE at = "Pi" -> <<"Pi">>
      [] at = "P"  -> <<"P", "Pi">>
      [] at = "S"  -> <<"S", "P", "Pi">>
      [] OTHER     -> <<"T", "P", "Pi">>

IsPrivateStep(step) ==
    IF step \in Places THEN priv[step] ELSE FALSE

\* Pass 1: Admin row or live elevation anywhere on walk (passes None and Private).
Pass1Admin(p, walk) ==
    \E i \in 1..Len(walk) :
        LET step == walk[i] IN
        \/ roleRow[<<step, p>>] = "admin"
        \/ (step \in Places /\ elev[<<step, p>>])

\* Pass 2 reach: up to and including first Private step (or full walk if SKIP_PRIVATE_STOP).
ReachOf(walk) ==
    IF SKIP_PRIVATE_STOP THEN Len(walk)
    ELSE IF \E i \in 1..Len(walk) : IsPrivateStep(walk[i])
         THEN CHOOSE i \in 1..Len(walk) :
                IsPrivateStep(walk[i]) /\ \A j \in 1..(i - 1) : ~IsPrivateStep(walk[j])
         ELSE Len(walk)

\* Nearest non-absent row of party p within the first reach steps of walk.
HasRowWithin(p, walk, reach) ==
    \E i \in 1..reach : roleRow[<<walk[i], p>>] /= "absent"

NearestStepIdx(p, walk, reach) ==
    CHOOSE i \in 1..reach :
        roleRow[<<walk[i], p>>] /= "absent"
        /\ \A j \in 1..(i - 1) : roleRow[<<walk[j], p>>] = "absent"

RoleAtWalk(p, walk) ==
    IF Pass1Admin(p, walk) THEN "admin"
    ELSE LET reach == ReachOf(walk) IN
         IF HasRowWithin(p, walk, reach)
         THEN LET idx == NearestStepIdx(p, walk, reach)
                  r == roleRow[<<walk[idx], p>>]
              IN IF r = "none" THEN "none" ELSE r
         ELSE "none"

ExtrasAtWalk(p, walk) ==
    IF Pass1Admin(p, walk) THEN
        IF LEAK_EXTRAS_UNDER_ELEV THEN
            \E i \in 1..Len(walk) : rowExtras[<<walk[i], p>>]
        ELSE FALSE
    ELSE LET reach == ReachOf(walk) IN
         IF HasRowWithin(p, walk, reach)
         THEN LET idx == NearestStepIdx(p, walk, reach) IN
              IF roleRow[<<walk[idx], p>>] = "none" THEN FALSE
              ELSE rowExtras[<<walk[idx], p>>]
         ELSE FALSE

\* Role on thing T (living at P) opened from S below P.
ThingNone(p) ==
    /\ ~SKIP_THING_NONE
    /\ RoleAtWalk(p, WalkOf("T")) = "none"
    /\ roleRow[<<"T", p>>] = "none"

ThingRoleInS(p) ==
    LET home == RoleAtWalk(p, WalkOf("T"))
        through == RoleAtWalk(p, WalkOf("S"))
    IN IF ThingNone(p) \/ through = "none" THEN "none"
       ELSE LET capped == IF SKIP_AGENT_CAP THEN through ELSE LowerRole(through, "participant")
            IN HigherRole(home, capped)

AuthorizedForS(p) == RoleAtWalk(p, WalkOf("S")) /= "none"

HasOutsideAgentGrant ==
    \/ elev[<<"P", "agentS">>]
    \/ elev[<<"Pi", "agentS">>]
    \/ (roleRow[<<"P", "agentS">>] \notin {"absent", "none"})
    \/ (roleRow[<<"Pi", "agentS">>] \notin {"absent", "none"})
    \/ (roleRow[<<"T", "agentS">>] \notin {"absent", "none"})

Init ==
    /\ priv = [w \in Places |-> FALSE]
    /\ roleRow = [k \in Targets \X Parties |->
            IF k = <<"Pi", "owner">> THEN "admin"
            ELSE IF k = <<"P", "part">> THEN "editor"
            ELSE IF k = <<"S", "agentS">> THEN "editor"
            ELSE "absent"]
    /\ rowExtras = [k \in Targets \X Parties |->
            IF k = <<"S", "agentS">> THEN TRUE ELSE FALSE]
    /\ elev = [k \in Places \X Parties |-> FALSE]
    /\ subs = {"owner", "part", "agentS"}
    /\ leakedPayload = FALSE

\* Grant outside elevation to agentS at P (triggers atomic closeOutside -> priv["S"] = TRUE).
GrantAgentElevationAtP ==
    /\ ~elev[<<"P", "agentS">>]
    /\ elev' = [elev EXCEPT ![<<"P", "agentS">>] = TRUE]
    /\ priv' = IF SKIP_CLOSE_OUTSIDE THEN priv ELSE [priv EXCEPT !["S"] = TRUE]
    /\ subs' = IF PUBLISH_BEFORE_REVOKE THEN subs ELSE {p \in subs : RoleAtWalk(p, WalkOf("S")) /= "none" /\ (p /= "part" \/ SKIP_CLOSE_OUTSIDE)}
    /\ UNCHANGED <<roleRow, rowExtras, leakedPayload>>

\* Revoke or expire agentS elevation at P; underlying role rows remain untouched.
RevokeOrExpireAgentElevation ==
    /\ elev[<<"P", "agentS">>]
    /\ elev' = [elev EXCEPT ![<<"P", "agentS">>] = FALSE]
    /\ UNCHANGED <<priv, roleRow, rowExtras, subs, leakedPayload>>

\* Grant explicit Editor row directly on T to agentS (triggers atomic closeOutside).
GrantExplicitThingRowToAgent ==
    /\ roleRow[<<"T", "agentS">>] = "absent"
    /\ roleRow' = [roleRow EXCEPT ![<<"T", "agentS">>] = "editor"]
    /\ priv' = IF SKIP_CLOSE_OUTSIDE THEN priv ELSE [priv EXCEPT !["S"] = TRUE]
    /\ subs' = IF PUBLISH_BEFORE_REVOKE THEN subs ELSE {p \in subs : p /= "part" \/ SKIP_CLOSE_OUTSIDE}
    /\ UNCHANGED <<rowExtras, elev, leakedPayload>>

\* Remove explicit row on T for agentS.
RemoveExplicitThingRowFromAgent ==
    /\ roleRow[<<"T", "agentS">>] /= "absent"
    /\ roleRow' = [roleRow EXCEPT ![<<"T", "agentS">>] = "absent"]
    /\ UNCHANGED <<priv, rowExtras, elev, subs, leakedPayload>>

\* Place direct None (thing_none) on T for part.
SetThingNoneForPart ==
    /\ roleRow[<<"T", "part">>] = "absent"
    /\ roleRow' = [roleRow EXCEPT ![<<"T", "part">>] = "none"]
    /\ UNCHANGED <<priv, rowExtras, elev, subs, leakedPayload>>

ClearThingNoneForPart ==
    /\ roleRow[<<"T", "part">>] = "none"
    /\ roleRow' = [roleRow EXCEPT ![<<"T", "part">>] = "absent"]
    /\ UNCHANGED <<priv, rowExtras, elev, subs, leakedPayload>>

\* Toggle Private on S (openRefusal blocks FALSE while outside agent grant exists).
SetSPrivate ==
    /\ ~priv["S"]
    /\ priv' = [priv EXCEPT !["S"] = TRUE]
    /\ subs' = IF PUBLISH_BEFORE_REVOKE THEN subs ELSE {p \in subs : p /= "part"}
    /\ UNCHANGED <<roleRow, rowExtras, elev, leakedPayload>>

SetSOpen ==
    /\ priv["S"]
    /\ (SKIP_OPEN_REFUSAL \/ ~HasOutsideAgentGrant)
    /\ priv' = [priv EXCEPT !["S"] = FALSE]
    /\ UNCHANGED <<roleRow, rowExtras, elev, subs, leakedPayload>>

\* Subscribe only if currently authorized.
Subscribe(p) ==
    /\ p \notin subs
    /\ AuthorizedForS(p)
    /\ subs' = subs \cup {p}
    /\ UNCHANGED <<priv, roleRow, rowExtras, elev, leakedPayload>>

\* Publish payload: must revoke unauthorized readers first (unless PUBLISH_BEFORE_REVOKE).
Publish ==
    IF PUBLISH_BEFORE_REVOKE THEN
        /\ leakedPayload' = (leakedPayload \/ \E p \in subs : ~AuthorizedForS(p))
        /\ UNCHANGED <<priv, roleRow, rowExtras, elev, subs>>
    ELSE
        /\ subs' = {p \in subs : AuthorizedForS(p)}
        /\ leakedPayload' = leakedPayload
        /\ UNCHANGED <<priv, roleRow, rowExtras, elev>>

Next ==
    \/ GrantAgentElevationAtP
    \/ RevokeOrExpireAgentElevation
    \/ GrantExplicitThingRowToAgent
    \/ RemoveExplicitThingRowFromAgent
    \/ SetThingNoneForPart
    \/ ClearThingNoneForPart
    \/ SetSPrivate
    \/ SetSOpen
    \/ \E p \in Parties : Subscribe(p)
    \/ Publish

Spec == Init /\ [][Next]_vars

\* 1. Elevation/outside-grant forces S Private atomically (closeOutside + openRefusal).
InvElevationForcesPrivate ==
    HasOutsideAgentGrant => priv["S"]

\* 2. SessionAgent ceiling: without outside elevation or explicit row on T,
\*    agentS is capped at <= Participant on inherited thing T (and Editor in S).
InvAgentCeiling ==
    /\ RoleAtWalk("agentS", WalkOf("S")) \in {"editor", "admin"}
    /\ (~HasOutsideAgentGrant) => (Rank(ThingRoleInS("agentS")) <= Rank("participant"))
    /\ (roleRow[<<"T", "agentS">>] = "editor") => (Rank(ThingRoleInS("agentS")) >= Rank("editor"))

\* 3. No private leakage: when S is Private, non-admin part (only granted at P above S) has role "none" in S.
InvNoPrivateLeak ==
    priv["S"] => (RoleAtWalk("part", WalkOf("S")) = "none")

\* 4. thing_none blocks non-admin part on T even from S below.
InvThingNoneBlocks ==
    (roleRow[<<"T", "part">>] = "none") => (ThingRoleInS("part") = "none")

\* 5. Elevation / Pass 1 Admin never inherits plugin extras.
InvExtrasIsolated ==
    elev[<<"P", "agentS">>] => ~ExtrasAtWalk("agentS", WalkOf("S"))

\* 6. Revoke-before-publish: no unauthorized subscriber ever receives a published payload.
InvRevokeBeforePublish ==
    ~leakedPayload
====
