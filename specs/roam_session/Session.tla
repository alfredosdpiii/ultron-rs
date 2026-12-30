---------------------------- MODULE Session ----------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Sessions,
    Principals,
    MaxJournalLen,
    MaxEpoch,
    AllowAccessBypass,
    AllowDualEpoch,
    AllowRemovedWorkerAlive,
    AllowBadForkPrefix

VARIABLES
    sessionState,     \* [Sessions -> {"absent", "active", "archived", "removed"}]
    isPrivate,        \* [Sessions -> BOOLEAN]
    accessGrant,      \* [Sessions -> SUBSET Principals]
    subscribers,      \* [Sessions -> SUBSET Principals]
    acceptedSubmitOk, \* BOOLEAN: tracks whether every accepted submit had access
    workerAlive,      \* [Sessions -> BOOLEAN]
    activeEpochs,     \* [Sessions -> SUBSET (1..MaxEpoch)]
    nextEpoch,        \* [Sessions -> 1..(MaxEpoch + 1)]
    journal,          \* [Sessions -> Seq(1..MaxJournalLen)]
    forkExpected      \* [Sessions -> Seq(1..MaxJournalLen)] (non-empty for forked sessions)

vars == <<sessionState, isPrivate, accessGrant, subscribers, acceptedSubmitOk,
          workerAlive, activeEpochs, nextEpoch, journal, forkExpected>>

CanAccess(s, p) ==
    /\ sessionState[s] = "active"
    /\ p \in accessGrant[s]

IsPrefix(pref, seq) ==
    /\ Len(pref) <= Len(seq)
    /\ \A i \in 1..Len(pref) : pref[i] = seq[i]

Init ==
    /\ sessionState = [s \in Sessions |-> "absent"]
    /\ isPrivate = [s \in Sessions |-> FALSE]
    /\ accessGrant = [s \in Sessions |-> {}]
    /\ subscribers = [s \in Sessions |-> {}]
    /\ acceptedSubmitOk = TRUE
    /\ workerAlive = [s \in Sessions |-> FALSE]
    /\ activeEpochs = [s \in Sessions |-> {}]
    /\ nextEpoch = [s \in Sessions |-> 1]
    /\ journal = [s \in Sessions |-> <<>>]
    /\ forkExpected = [s \in Sessions |-> <<>>]

Create(s, owner, priv) ==
    /\ sessionState[s] = "absent"
    /\ nextEpoch[s] <= MaxEpoch
    /\ sessionState' = [sessionState EXCEPT ![s] = "active"]
    /\ isPrivate' = [isPrivate EXCEPT ![s] = priv]
    /\ accessGrant' = [accessGrant EXCEPT ![s] = IF priv THEN {owner} ELSE Principals]
    /\ subscribers' = subscribers
    /\ acceptedSubmitOk' = acceptedSubmitOk
    /\ workerAlive' = [workerAlive EXCEPT ![s] = TRUE]
    /\ activeEpochs' = [activeEpochs EXCEPT ![s] = {nextEpoch[s]}]
    /\ nextEpoch' = [nextEpoch EXCEPT ![s] = nextEpoch[s] + 1]
    /\ journal' = [journal EXCEPT ![s] = <<>>]
    /\ forkExpected' = [forkExpected EXCEPT ![s] = <<>>]

Subscribe(s, p) ==
    /\ sessionState[s] = "active"
    /\ p \notin subscribers[s]
    /\ (CanAccess(s, p) \/ AllowAccessBypass)
    /\ subscribers' = [subscribers EXCEPT ![s] = subscribers[s] \cup {p}]
    /\ UNCHANGED <<sessionState, isPrivate, accessGrant, acceptedSubmitOk,
                   workerAlive, activeEpochs, nextEpoch, journal, forkExpected>>

Submit(s, p) ==
    /\ sessionState[s] = "active"
    /\ workerAlive[s]
    /\ Len(journal[s]) < MaxJournalLen
    /\ (CanAccess(s, p) \/ AllowAccessBypass)
    /\ journal' = [journal EXCEPT ![s] = Append(journal[s], Len(journal[s]) + 1)]
    /\ acceptedSubmitOk' = (acceptedSubmitOk /\ CanAccess(s, p))
    /\ UNCHANGED <<sessionState, isPrivate, accessGrant, subscribers,
                   workerAlive, activeEpochs, nextEpoch, forkExpected>>

PrivateMove(s, owner) ==
    /\ sessionState[s] = "active"
    /\ ~isPrivate[s]
    /\ isPrivate' = [isPrivate EXCEPT ![s] = TRUE]
    /\ accessGrant' = [accessGrant EXCEPT ![s] = {owner}]
    /\ subscribers' = [subscribers EXCEPT ![s] =
            IF AllowAccessBypass THEN subscribers[s] ELSE subscribers[s] \cap {owner}]
    /\ UNCHANGED <<sessionState, acceptedSubmitOk, workerAlive, activeEpochs,
                   nextEpoch, journal, forkExpected>>

RotateEpochOnApply(s) ==
    /\ sessionState[s] = "active"
    /\ workerAlive[s]
    /\ nextEpoch[s] <= MaxEpoch
    /\ activeEpochs' = [activeEpochs EXCEPT ![s] =
            IF AllowDualEpoch THEN activeEpochs[s] \cup {nextEpoch[s]} ELSE {nextEpoch[s]}]
    /\ nextEpoch' = [nextEpoch EXCEPT ![s] = nextEpoch[s] + 1]
    /\ UNCHANGED <<sessionState, isPrivate, accessGrant, subscribers,
                   acceptedSubmitOk, workerAlive, journal, forkExpected>>

Fork(src, dst, owner) ==
    /\ src # dst
    /\ sessionState[src] = "active"
    /\ sessionState[dst] = "absent"
    /\ Len(journal[src]) > 0
    /\ CanAccess(src, owner)
    /\ nextEpoch[dst] <= MaxEpoch
    /\ sessionState' = [sessionState EXCEPT ![dst] = "active"]
    /\ isPrivate' = [isPrivate EXCEPT ![dst] = isPrivate[src]]
    /\ accessGrant' = [accessGrant EXCEPT ![dst] = accessGrant[src]]
    /\ subscribers' = subscribers
    /\ acceptedSubmitOk' = acceptedSubmitOk
    /\ workerAlive' = [workerAlive EXCEPT ![dst] = TRUE]
    /\ activeEpochs' = [activeEpochs EXCEPT ![dst] = {nextEpoch[dst]}]
    /\ nextEpoch' = [nextEpoch EXCEPT ![dst] = nextEpoch[dst] + 1]
    /\ journal' = [journal EXCEPT ![dst] =
            IF AllowBadForkPrefix THEN <<>> ELSE journal[src]]
    /\ forkExpected' = [forkExpected EXCEPT ![dst] = journal[src]]

Archive(s) ==
    /\ sessionState[s] = "active"
    /\ sessionState' = [sessionState EXCEPT ![s] = "archived"]
    /\ subscribers' = [subscribers EXCEPT ![s] = {}]
    /\ UNCHANGED <<isPrivate, accessGrant, acceptedSubmitOk, workerAlive,
                   activeEpochs, nextEpoch, journal, forkExpected>>

Restore(s) ==
    /\ sessionState[s] = "archived"
    /\ sessionState' = [sessionState EXCEPT ![s] = "active"]
    /\ UNCHANGED <<isPrivate, accessGrant, subscribers, acceptedSubmitOk,
                   workerAlive, activeEpochs, nextEpoch, journal, forkExpected>>

Remove(s) ==
    /\ sessionState[s] \in {"active", "archived"}
    /\ sessionState' = [sessionState EXCEPT ![s] = "removed"]
    /\ subscribers' = [subscribers EXCEPT ![s] = {}]
    /\ workerAlive' = [workerAlive EXCEPT ![s] =
            IF AllowRemovedWorkerAlive THEN workerAlive[s] ELSE FALSE]
    /\ activeEpochs' = [activeEpochs EXCEPT ![s] =
            IF AllowRemovedWorkerAlive THEN activeEpochs[s] ELSE {}]
    /\ UNCHANGED <<isPrivate, accessGrant, acceptedSubmitOk, nextEpoch,
                   journal, forkExpected>>

Next ==
    \/ \E s \in Sessions, p \in Principals, priv \in BOOLEAN : Create(s, p, priv)
    \/ \E s \in Sessions, p \in Principals : Subscribe(s, p)
    \/ \E s \in Sessions, p \in Principals : Submit(s, p)
    \/ \E s \in Sessions, p \in Principals : PrivateMove(s, p)
    \/ \E s \in Sessions : RotateEpochOnApply(s)
    \/ \E src \in Sessions, dst \in Sessions, p \in Principals : Fork(src, dst, p)
    \/ \E s \in Sessions : Archive(s)
    \/ \E s \in Sessions : Restore(s)
    \/ \E s \in Sessions : Remove(s)

Spec == Init /\ [][Next]_vars

InvAccessGatedSubscribeAndSubmit ==
    /\ acceptedSubmitOk
    /\ \A s \in Sessions : \A p \in subscribers[s] : CanAccess(s, p)

InvOneActiveEpochPerSession ==
    \A s \in Sessions : Cardinality(activeEpochs[s]) <= 1

InvRemovedSessionStopsWorker ==
    \A s \in Sessions :
        sessionState[s] = "removed" => (~workerAlive[s] /\ activeEpochs[s] = {})

InvForkPreservesBranchPrefix ==
    \A s \in Sessions :
        Len(forkExpected[s]) > 0 => IsPrefix(forkExpected[s], journal[s])

========================================================================
