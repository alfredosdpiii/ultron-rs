--------------------------- MODULE ToolDispatch ---------------------------
EXTENDS Naturals

CONSTANTS
  Sessions,
  Calls,
  ALLOW_MISSING_WORK_GRANT,
  ALLOW_PROTECTED_ROOT,
  ALLOW_CANCEL_CONTINUES,
  ALLOW_PARTIAL_WRITE

VARIABLES
  workGrant,
  callState,
  callSession,
  callProtected,
  callHadGrant,
  callWasCancelled,
  callMutated,
  filePhase

vars == <<workGrant, callState, callSession, callProtected, callHadGrant, callWasCancelled, callMutated, filePhase>>

\* Call lifecycle states: 0 = idle, 1 = active, 2 = done, 3 = halted, 4 = refused
CallStates == 0..4
\* File visibility phases: 0 = clean, 1 = staged, 2 = torn
FilePhases == 0..2

TypeOK ==
  /\ workGrant \in [Sessions -> BOOLEAN]
  /\ callState \in [Calls -> CallStates]
  /\ callSession \in [Calls -> Sessions]
  /\ callProtected \in [Calls -> BOOLEAN]
  /\ callHadGrant \in [Calls -> BOOLEAN]
  /\ callWasCancelled \in [Calls -> BOOLEAN]
  /\ callMutated \in [Calls -> BOOLEAN]
  /\ filePhase \in FilePhases

Init ==
  /\ workGrant = [s \in Sessions |-> FALSE]
  /\ callState = [c \in Calls |-> 0]
  /\ callSession = [c \in Calls |-> CHOOSE s \in Sessions : TRUE]
  /\ callProtected = [c \in Calls |-> FALSE]
  /\ callHadGrant = [c \in Calls |-> FALSE]
  /\ callWasCancelled = [c \in Calls |-> FALSE]
  /\ callMutated = [c \in Calls |-> FALSE]
  /\ filePhase = 0

GrantWork(s) ==
  /\ ~workGrant[s]
  /\ workGrant' = [workGrant EXCEPT ![s] = TRUE]
  /\ UNCHANGED <<callState, callSession, callProtected, callHadGrant, callWasCancelled, callMutated, filePhase>>

RevokeWork(s) ==
  /\ workGrant[s]
  /\ workGrant' = [workGrant EXCEPT ![s] = FALSE]
  /\ UNCHANGED <<callState, callSession, callProtected, callHadGrant, callWasCancelled, callMutated, filePhase>>

DispatchRefused(c, s, isProt) ==
  /\ callState[c] = 0
  /\ (~workGrant[s] \/ isProt)
  /\ callState' = [callState EXCEPT ![c] = 4]
  /\ callSession' = [callSession EXCEPT ![c] = s]
  /\ callProtected' = [callProtected EXCEPT ![c] = isProt]
  /\ callHadGrant' = [callHadGrant EXCEPT ![c] = workGrant[s]]
  /\ UNCHANGED <<workGrant, callWasCancelled, callMutated, filePhase>>

DispatchAllowed(c, s) ==
  /\ callState[c] = 0
  /\ workGrant[s]
  /\ callState' = [callState EXCEPT ![c] = 1]
  /\ callSession' = [callSession EXCEPT ![c] = s]
  /\ callProtected' = [callProtected EXCEPT ![c] = FALSE]
  /\ callHadGrant' = [callHadGrant EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<workGrant, callWasCancelled, callMutated, filePhase>>

DispatchBugMissingGrant(c, s) ==
  /\ ALLOW_MISSING_WORK_GRANT
  /\ callState[c] = 0
  /\ ~workGrant[s]
  /\ callState' = [callState EXCEPT ![c] = 1]
  /\ callSession' = [callSession EXCEPT ![c] = s]
  /\ callProtected' = [callProtected EXCEPT ![c] = FALSE]
  /\ callHadGrant' = [callHadGrant EXCEPT ![c] = FALSE]
  /\ UNCHANGED <<workGrant, callWasCancelled, callMutated, filePhase>>

DispatchBugProtectedRoot(c, s) ==
  /\ ALLOW_PROTECTED_ROOT
  /\ callState[c] = 0
  /\ workGrant[s]
  /\ callState' = [callState EXCEPT ![c] = 1]
  /\ callSession' = [callSession EXCEPT ![c] = s]
  /\ callProtected' = [callProtected EXCEPT ![c] = TRUE]
  /\ callHadGrant' = [callHadGrant EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<workGrant, callWasCancelled, callMutated, filePhase>>

StageAtomicWrite(c) ==
  /\ callState[c] = 1
  /\ ~callWasCancelled[c]
  /\ filePhase = 0
  /\ filePhase' = IF ALLOW_PARTIAL_WRITE THEN 2 ELSE 1
  /\ UNCHANGED <<workGrant, callState, callSession, callProtected, callHadGrant, callWasCancelled, callMutated>>

CancelCall(c) ==
  /\ callState[c] = 1
  /\ ~callWasCancelled[c]
  /\ callWasCancelled' = [callWasCancelled EXCEPT ![c] = TRUE]
  /\ callState' = IF ALLOW_CANCEL_CONTINUES THEN callState ELSE [callState EXCEPT ![c] = 3]
  /\ filePhase' = IF filePhase = 1 THEN 0 ELSE filePhase
  /\ UNCHANGED <<workGrant, callSession, callProtected, callHadGrant, callMutated>>

CompleteCall(c) ==
  /\ callState[c] = 1
  /\ (~callWasCancelled[c] \/ ALLOW_CANCEL_CONTINUES)
  /\ callState' = [callState EXCEPT ![c] = 2]
  /\ callMutated' = [callMutated EXCEPT ![c] = TRUE]
  /\ filePhase' = IF filePhase = 1 THEN 0 ELSE filePhase
  /\ UNCHANGED <<workGrant, callSession, callProtected, callHadGrant, callWasCancelled>>

Next ==
  \/ \E s \in Sessions : GrantWork(s) \/ RevokeWork(s)
  \/ \E c \in Calls, s \in Sessions, isProt \in BOOLEAN : DispatchRefused(c, s, isProt)
  \/ \E c \in Calls, s \in Sessions :
       DispatchAllowed(c, s) \/ DispatchBugMissingGrant(c, s) \/ DispatchBugProtectedRoot(c, s)
  \/ \E c \in Calls : StageAtomicWrite(c) \/ CancelCall(c) \/ CompleteCall(c)

Spec == Init /\ [][Next]_vars

InvWorkGrantRequired ==
  \A c \in Calls : callState[c] \in {1, 2} => callHadGrant[c] = TRUE

InvProtectedRootBlocked ==
  \A c \in Calls : callState[c] \in {1, 2} => ~callProtected[c]

InvCancelStopsExecution ==
  \A c \in Calls : callWasCancelled[c] => (callState[c] = 3 /\ ~callMutated[c])

InvNoPartialWriteVisible ==
  filePhase # 2

=============================================================================
