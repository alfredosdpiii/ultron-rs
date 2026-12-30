---- MODULE Auth ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Devices,
    MaxTime,
    ALLOW_DOUBLE_REDEMPTION,
    SKIP_CLOSE_ON_REVOKE,
    REVOKE_ALL_DEVICES,
    ALLOW_EXPIRED_TOKEN

VARIABLES
    now,
    inviteSpent,
    inviteWinner,
    signInActive,
    signInExpiresAt,
    signInRevoked,
    wsOpen,
    crossDeviceClosed,
    admittedExpired

vars == <<now, inviteSpent, inviteWinner, signInActive, signInExpiresAt, signInRevoked, wsOpen, crossDeviceClosed, admittedExpired>>

Init ==
    /\ now = 0
    /\ inviteSpent = FALSE
    /\ inviteWinner = {}
    /\ signInActive = [d \in Devices |-> FALSE]
    /\ signInExpiresAt = [d \in Devices |-> 0]
    /\ signInRevoked = [d \in Devices |-> FALSE]
    /\ wsOpen = [d \in Devices |-> FALSE]
    /\ crossDeviceClosed = FALSE
    /\ admittedExpired = FALSE

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ UNCHANGED <<inviteSpent, inviteWinner, signInActive, signInExpiresAt, signInRevoked, wsOpen, crossDeviceClosed, admittedExpired>>

RedeemOwner(d) ==
    /\ ~signInActive[d]
    /\ ~signInRevoked[d]
    /\ signInActive' = [signInActive EXCEPT ![d] = TRUE]
    /\ signInExpiresAt' = [signInExpiresAt EXCEPT ![d] = now + 2]
    /\ UNCHANGED <<now, inviteSpent, inviteWinner, signInRevoked, wsOpen, crossDeviceClosed, admittedExpired>>

RedeemOneUseInvite(d) ==
    /\ ~signInActive[d]
    /\ ~signInRevoked[d]
    /\ (ALLOW_DOUBLE_REDEMPTION \/ ~inviteSpent)
    /\ inviteSpent' = TRUE
    /\ inviteWinner' = inviteWinner \cup {d}
    /\ signInActive' = [signInActive EXCEPT ![d] = TRUE]
    /\ signInExpiresAt' = [signInExpiresAt EXCEPT ![d] = now + 2]
    /\ UNCHANGED <<now, signInRevoked, wsOpen, crossDeviceClosed, admittedExpired>>

OpenWs(d) ==
    /\ signInActive[d]
    /\ ~signInRevoked[d]
    /\ ~wsOpen[d]
    /\ IF now < signInExpiresAt[d] THEN
           /\ wsOpen' = [wsOpen EXCEPT ![d] = TRUE]
           /\ UNCHANGED admittedExpired
       ELSE
           /\ ALLOW_EXPIRED_TOKEN
           /\ wsOpen' = [wsOpen EXCEPT ![d] = TRUE]
           /\ admittedExpired' = TRUE
    /\ UNCHANGED <<now, inviteSpent, inviteWinner, signInActive, signInExpiresAt, signInRevoked, crossDeviceClosed>>

RevokeSignIn(d) ==
    /\ signInActive[d]
    /\ ~signInRevoked[d]
    /\ signInActive' = [signInActive EXCEPT ![d] = FALSE]
    /\ signInRevoked' = [signInRevoked EXCEPT ![d] = TRUE]
    /\ IF SKIP_CLOSE_ON_REVOKE THEN
           /\ UNCHANGED <<wsOpen, crossDeviceClosed>>
       ELSE IF REVOKE_ALL_DEVICES THEN
           /\ wsOpen' = [x \in Devices |-> FALSE]
           /\ crossDeviceClosed' = (crossDeviceClosed \/ (\E x \in Devices : x /= d /\ wsOpen[x]))
       ELSE
           /\ wsOpen' = [wsOpen EXCEPT ![d] = FALSE]
           /\ UNCHANGED crossDeviceClosed
    /\ UNCHANGED <<now, inviteSpent, inviteWinner, signInExpiresAt, admittedExpired>>

CloseWs(d) ==
    /\ wsOpen[d]
    /\ wsOpen' = [wsOpen EXCEPT ![d] = FALSE]
    /\ UNCHANGED <<now, inviteSpent, inviteWinner, signInActive, signInExpiresAt, signInRevoked, crossDeviceClosed, admittedExpired>>

Next ==
    \/ Tick
    \/ \E d \in Devices :
        \/ RedeemOwner(d)
        \/ RedeemOneUseInvite(d)
        \/ OpenWs(d)
        \/ RevokeSignIn(d)
        \/ CloseWs(d)

Spec == Init /\ [][Next]_vars

InvOneUseRedemption ==
    Cardinality(inviteWinner) <= 1

InvRevokedClosesLinks ==
    \A d \in Devices : signInRevoked[d] => ~wsOpen[d]

InvNoCrossDeviceLogout ==
    ~crossDeviceClosed

InvExpiredTokenDenied ==
    ~admittedExpired
====
