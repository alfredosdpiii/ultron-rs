---------------------------- MODULE CodemodeSandbox ----------------------------
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
  Sessions,
  Calls,
  MaxFuel,
  MaxMemory,
  ALLOW_DOUBLE_DISPATCH,
  ALLOW_UNBOUNDED_FUEL,
  ALLOW_CROSS_SESSION_LEAK,
  ALLOW_POST_CANCEL_CALL

VARIABLES
  activeSession,
  phase,
  fuelUsed,
  memUsed,
  dispatchedCount,
  postCancelCalls,
  sessionLeak

vars == <<activeSession, phase, fuelUsed, memUsed, dispatchedCount, postCancelCalls, sessionLeak>>

Phases == {"idle", "running", "aborted", "terminated"}

TypeOK ==
  /\ activeSession \in Sessions \cup {"none"}
  /\ phase \in Phases
  /\ fuelUsed \in Nat
  /\ memUsed \in Nat
  /\ dispatchedCount \in [Calls -> Nat]
  /\ postCancelCalls \in Nat
  /\ sessionLeak \in BOOLEAN

Init ==
  /\ activeSession = "none"
  /\ phase = "idle"
  /\ fuelUsed = 0
  /\ memUsed = 0
  /\ dispatchedCount = [c \in Calls |-> 0]
  /\ postCancelCalls = 0
  /\ sessionLeak = FALSE

StartIsolate(s) ==
  /\ phase \in {"idle", "terminated"}
  /\ activeSession' = s
  /\ phase' = "running"
  /\ fuelUsed' = 0
  /\ memUsed' = 0
  /\ dispatchedCount' = [c \in Calls |-> 0]
  /\ postCancelCalls' = 0
  /\ IF ALLOW_CROSS_SESSION_LEAK /\ activeSession # "none" /\ activeSession # s
     THEN sessionLeak' = TRUE
     ELSE sessionLeak' = FALSE

ConsumeFuel ==
  /\ phase = "running"
  /\ IF ALLOW_UNBOUNDED_FUEL
     THEN /\ fuelUsed' = fuelUsed + 1
          /\ memUsed' = memUsed + 1
          /\ phase' = "running"
     ELSE /\ fuelUsed < MaxFuel
          /\ memUsed < MaxMemory
          /\ fuelUsed' = fuelUsed + 1
          /\ memUsed' = memUsed + 1
          /\ phase' = IF fuelUsed + 1 = MaxFuel \/ memUsed + 1 = MaxMemory
                      THEN "terminated"
                      ELSE "running"
  /\ UNCHANGED <<activeSession, dispatchedCount, postCancelCalls, sessionLeak>>

DispatchCall(c) ==
  /\ phase = "running"
  /\ IF ALLOW_DOUBLE_DISPATCH
     THEN dispatchedCount[c] <= 1
     ELSE dispatchedCount[c] = 0
  /\ dispatchedCount' = [dispatchedCount EXCEPT ![c] = @ + 1]
  /\ UNCHANGED <<activeSession, phase, fuelUsed, memUsed, postCancelCalls, sessionLeak>>

CancelExecution ==
  /\ phase = "running"
  /\ phase' = "aborted"
  /\ UNCHANGED <<activeSession, fuelUsed, memUsed, dispatchedCount, postCancelCalls, sessionLeak>>

AttemptPostCancelCall(c) ==
  /\ phase = "aborted"
  /\ ALLOW_POST_CANCEL_CALL
  /\ postCancelCalls' = postCancelCalls + 1
  /\ UNCHANGED <<activeSession, phase, fuelUsed, memUsed, dispatchedCount, sessionLeak>>

Terminate ==
  /\ phase \in {"running", "aborted"}
  /\ phase' = "terminated"
  /\ UNCHANGED <<activeSession, fuelUsed, memUsed, dispatchedCount, postCancelCalls, sessionLeak>>

Next ==
  \/ \E s \in Sessions : StartIsolate(s)
  \/ ConsumeFuel
  \/ \E c \in Calls : DispatchCall(c)
  \/ CancelExecution
  \/ \E c \in Calls : AttemptPostCancelCall(c)
  \/ Terminate

Spec == Init /\ [][Next]_vars

InvSingleDispatchPerCallId ==
  \A c \in Calls : dispatchedCount[c] <= 1

InvBoundedFuelAndMemory ==
  /\ fuelUsed <= MaxFuel
  /\ memUsed <= MaxMemory

InvNoCrossSessionLeak ==
  sessionLeak = FALSE

InvNoPostCancelToolCall ==
  postCancelCalls = 0

StateConstraint ==
  /\ fuelUsed <= MaxFuel + 1
  /\ memUsed <= MaxMemory + 1
  /\ postCancelCalls <= 1
================================================================================
