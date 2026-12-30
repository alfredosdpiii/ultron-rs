---- MODULE Ports ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Forwards,
    Addrs,
    Callers,
    ALLOW_CREDENTIAL_LEAK,
    ALLOW_REVOKE_KEEPS_TRAFFIC,
    ALLOW_PRIVATE_ANON_ACCESS,
    ALLOW_ADDRESS_COLLISION

VARIABLES
    fwdState,       \* [Forwards -> {"None", "Active", "Withdrawn"}]
    fwdAddr,        \* [Forwards -> Addrs \cup {"none"}]
    fwdVis,         \* [Forwards -> {"Private", "Public"}]
    fwdEpoch,       \* [Forwards -> 0..2]
    ownerActive,    \* BOOLEAN
    connOpen,       \* BOOLEAN
    connFwd,        \* Forwards \cup {"none"}
    connVis,        \* {"None", "Private", "Public"}
    connEpoch,      \* 0..2
    connAuthed,     \* BOOLEAN
    connLeakedCreds \* BOOLEAN

vars == <<fwdState, fwdAddr, fwdVis, fwdEpoch, ownerActive,
          connOpen, connFwd, connVis, connEpoch, connAuthed, connLeakedCreds>>

Init ==
    /\ fwdState = [f \in Forwards |-> "None"]
    /\ fwdAddr = [f \in Forwards |-> "none"]
    /\ fwdVis = [f \in Forwards |-> "Private"]
    /\ fwdEpoch = [f \in Forwards |-> 0]
    /\ ownerActive = TRUE
    /\ connOpen = FALSE
    /\ connFwd = "none"
    /\ connVis = "None"
    /\ connEpoch = 0
    /\ connAuthed = FALSE
    /\ connLeakedCreds = FALSE

AddrInUse(a) ==
    \E g \in Forwards : fwdState[g] = "Active" /\ fwdAddr[g] = a

OpenForward(f, a, vis) ==
    /\ ownerActive
    /\ fwdState[f] # "Active"
    /\ (ALLOW_ADDRESS_COLLISION \/ ~AddrInUse(a))
    /\ fwdState' = [fwdState EXCEPT ![f] = "Active"]
    /\ fwdAddr' = [fwdAddr EXCEPT ![f] = a]
    /\ fwdVis' = [fwdVis EXCEPT ![f] = vis]
    /\ fwdEpoch' = [fwdEpoch EXCEPT ![f] = IF fwdEpoch[f] < 2 THEN fwdEpoch[f] + 1 ELSE 2]
    /\ UNCHANGED <<ownerActive, connOpen, connFwd, connVis, connEpoch, connAuthed, connLeakedCreds>>

Connect(f, caller) ==
    /\ ~connOpen
    /\ ownerActive
    /\ fwdState[f] = "Active"
    /\ LET authed == (caller = "owner")
       IN
       /\ (fwdVis[f] = "Public" \/ authed \/ ALLOW_PRIVATE_ANON_ACCESS)
       /\ connOpen' = TRUE
       /\ connFwd' = f
       /\ connVis' = fwdVis[f]
       /\ connEpoch' = fwdEpoch[f]
       /\ connAuthed' = authed
       /\ connLeakedCreds' = (IF authed /\ ALLOW_CREDENTIAL_LEAK THEN TRUE ELSE FALSE)
       /\ UNCHANGED <<fwdState, fwdAddr, fwdVis, fwdEpoch, ownerActive>>

RevokeGrant(f) ==
    /\ fwdState[f] = "Active"
    /\ fwdEpoch[f] < 2
    /\ fwdEpoch' = [fwdEpoch EXCEPT ![f] = fwdEpoch[f] + 1]
    /\ IF ~ALLOW_REVOKE_KEEPS_TRAFFIC /\ connOpen /\ connFwd = f
       THEN /\ connOpen' = FALSE
            /\ connFwd' = "none"
            /\ connVis' = "None"
            /\ connEpoch' = 0
            /\ connAuthed' = FALSE
            /\ connLeakedCreds' = FALSE
       ELSE UNCHANGED <<connOpen, connFwd, connVis, connEpoch, connAuthed, connLeakedCreds>>
    /\ UNCHANGED <<fwdState, fwdAddr, fwdVis, ownerActive>>

WithdrawForward(f) ==
    /\ fwdState[f] = "Active"
    /\ fwdState' = [fwdState EXCEPT ![f] = "Withdrawn"]
    /\ fwdAddr' = [fwdAddr EXCEPT ![f] = "none"]
    /\ IF ~ALLOW_REVOKE_KEEPS_TRAFFIC /\ connOpen /\ connFwd = f
       THEN /\ connOpen' = FALSE
            /\ connFwd' = "none"
            /\ connVis' = "None"
            /\ connEpoch' = 0
            /\ connAuthed' = FALSE
            /\ connLeakedCreds' = FALSE
       ELSE UNCHANGED <<connOpen, connFwd, connVis, connEpoch, connAuthed, connLeakedCreds>>
    /\ UNCHANGED <<fwdVis, fwdEpoch, ownerActive>>

RemoveOwner ==
    /\ ownerActive
    /\ ownerActive' = FALSE
    /\ fwdState' = [f \in Forwards |-> IF fwdState[f] = "Active" THEN "Withdrawn" ELSE fwdState[f]]
    /\ fwdAddr' = [f \in Forwards |-> "none"]
    /\ IF ~ALLOW_REVOKE_KEEPS_TRAFFIC /\ connOpen
       THEN /\ connOpen' = FALSE
            /\ connFwd' = "none"
            /\ connVis' = "None"
            /\ connEpoch' = 0
            /\ connAuthed' = FALSE
            /\ connLeakedCreds' = FALSE
       ELSE UNCHANGED <<connOpen, connFwd, connVis, connEpoch, connAuthed, connLeakedCreds>>
    /\ UNCHANGED <<fwdVis, fwdEpoch>>

CloseConn ==
    /\ connOpen
    /\ connOpen' = FALSE
    /\ connFwd' = "none"
    /\ connVis' = "None"
    /\ connEpoch' = 0
    /\ connAuthed' = FALSE
    /\ connLeakedCreds' = FALSE
    /\ UNCHANGED <<fwdState, fwdAddr, fwdVis, fwdEpoch, ownerActive>>

Next ==
    \/ \E f \in Forwards, a \in Addrs, vis \in {"Private", "Public"} : OpenForward(f, a, vis)
    \/ \E f \in Forwards, c \in Callers : Connect(f, c)
    \/ \E f \in Forwards : RevokeGrant(f)
    \/ \E f \in Forwards : WithdrawForward(f)
    \/ RemoveOwner
    \/ CloseConn

Spec == Init /\ [][Next]_vars

InvOriginCredentialsStripped ==
    ~connLeakedCreds

InvRevokeClosesTraffic ==
    connOpen =>
        /\ ownerActive
        /\ connFwd \in Forwards
        /\ fwdState[connFwd] = "Active"
        /\ connEpoch = fwdEpoch[connFwd]

InvPrivateForwardAuthRequired ==
    (connOpen /\ connVis = "Private") => connAuthed

InvNoAddressCollision ==
    \A f1, f2 \in Forwards :
        (f1 # f2 /\ fwdState[f1] = "Active" /\ fwdState[f2] = "Active")
            => fwdAddr[f1] # fwdAddr[f2]

====
