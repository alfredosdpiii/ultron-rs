------------------------- MODULE WorkerOwnership -------------------------
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
  Sessions,
  MaxEpoch,
  MaxCrashBudget,
  SAFE_SINGLE_FLIGHT,
  SAFE_FENCE_APPEND,
  SAFE_CRASH_BUDGET,
  SAFE_REAP_ON_STOP

VARIABLES
  state,
  epoch,
  liveChildren,
  demand,
  activeTools,
  workerGen,
  pendingGen,
  attempts,
  serverStopping,
  serverStopped,
  appends

vars == <<state, epoch, liveChildren, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

Gens == {1, 2}
Epochs == 1..MaxEpoch
States == {"Stopped", "Starting", "Ready", "Draining", "Crashed", "Exhausted"}

Init ==
  /\ state = [s \in Sessions |-> "Stopped"]
  /\ epoch = [s \in Sessions |-> 0]
  /\ liveChildren = [s \in Sessions |-> {}]
  /\ demand = [s \in Sessions |-> 0]
  /\ activeTools = [s \in Sessions |-> 0]
  /\ workerGen = [s \in Sessions |-> 0]
  /\ pendingGen = [s \in Sessions |-> 0]
  /\ attempts = [s \in Sessions |-> 0]
  /\ serverStopping = FALSE
  /\ serverStopped = FALSE
  /\ appends = {}

\* Single-flight ensure for session s with required generation g.
Ensure(s, g) ==
  /\ ~serverStopping
  /\ ~serverStopped
  /\ g \in Gens
  /\ \/ /\ state[s] \in {"Stopped", "Crashed"}
        /\ epoch[s] < MaxEpoch
        /\ LET nextE == epoch[s] + 1 IN
           /\ state' = [state EXCEPT ![s] = "Starting"]
           /\ epoch' = [epoch EXCEPT ![s] = nextE]
           /\ liveChildren' = [liveChildren EXCEPT ![s] = liveChildren[s] \cup {nextE}]
           /\ demand' = [demand EXCEPT ![s] = IF demand[s] < 2 THEN demand[s] + 1 ELSE demand[s]]
           /\ workerGen' = [workerGen EXCEPT ![s] = g]
           /\ pendingGen' = [pendingGen EXCEPT ![s] = 0]
           /\ UNCHANGED <<activeTools, attempts, serverStopping, serverStopped, appends>>
     \/ /\ state[s] = "Starting"
        /\ IF SAFE_SINGLE_FLIGHT THEN
             /\ demand' = [demand EXCEPT ![s] = IF demand[s] < 2 THEN demand[s] + 1 ELSE demand[s]]
             /\ UNCHANGED <<state, epoch, liveChildren, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>
           ELSE
             /\ epoch[s] < MaxEpoch
             /\ LET nextE == epoch[s] + 1 IN
                /\ epoch' = [epoch EXCEPT ![s] = nextE]
                /\ liveChildren' = [liveChildren EXCEPT ![s] = liveChildren[s] \cup {nextE}]
                /\ demand' = [demand EXCEPT ![s] = IF demand[s] < 2 THEN demand[s] + 1 ELSE demand[s]]
                /\ UNCHANGED <<state, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>
     \/ /\ state[s] = "Ready"
        /\ workerGen[s] = g
        /\ demand' = [demand EXCEPT ![s] = IF demand[s] < 2 THEN demand[s] + 1 ELSE demand[s]]
        /\ UNCHANGED <<state, epoch, liveChildren, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>
     \/ /\ state[s] = "Ready"
        /\ workerGen[s] /= g
        /\ state' = [state EXCEPT ![s] = "Draining"]
        /\ pendingGen' = [pendingGen EXCEPT ![s] = g]
        /\ demand' = [demand EXCEPT ![s] = IF demand[s] < 2 THEN demand[s] + 1 ELSE demand[s]]
        /\ UNCHANGED <<epoch, liveChildren, activeTools, workerGen, attempts, serverStopping, serverStopped, appends>>

\* Handshake completes for the current starting epoch.
HandshakeReady(s) ==
  /\ ~serverStopping
  /\ ~serverStopped
  /\ state[s] = "Starting"
  /\ epoch[s] \in liveChildren[s]
  /\ state' = [state EXCEPT ![s] = "Ready"]
  /\ UNCHANGED <<epoch, liveChildren, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

\* Drop one unit of demand.
DropDemand(s) ==
  /\ demand[s] > 0
  /\ demand' = [demand EXCEPT ![s] = demand[s] - 1]
  /\ UNCHANGED <<state, epoch, liveChildren, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

\* Active tool starts or finishes while Ready.
StartTool(s) ==
  /\ state[s] = "Ready"
  /\ activeTools[s] = 0
  /\ activeTools' = [activeTools EXCEPT ![s] = 1]
  /\ UNCHANGED <<state, epoch, liveChildren, demand, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

EndTool(s) ==
  /\ activeTools[s] > 0
  /\ activeTools' = [activeTools EXCEPT ![s] = activeTools[s] - 1]
  /\ UNCHANGED <<state, epoch, liveChildren, demand, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

\* Idle timeout only drains when demand = 0 and no active tools.
IdleTimeout(s) ==
  /\ ~serverStopping
  /\ state[s] = "Ready"
  /\ demand[s] = 0
  /\ activeTools[s] = 0
  /\ state' = [state EXCEPT ![s] = "Draining"]
  /\ UNCHANGED <<epoch, liveChildren, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped, appends>>

\* Fenced append attempt by some epoch e <= epoch[s].
AttemptAppend(s, e) ==
  /\ e \in 1..epoch[s]
  /\ LET isLiveReady == (state[s] = "Ready" /\ e = epoch[s] /\ e \in liveChildren[s]) IN
     IF SAFE_FENCE_APPEND THEN
       /\ isLiveReady
       /\ appends' = appends \cup {[s |-> s, e |-> e, superseded |-> FALSE]}
       /\ UNCHANGED <<state, epoch, liveChildren, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped>>
     ELSE
       /\ appends' = appends \cup {[s |-> s, e |-> e, superseded |-> ~isLiveReady]}
       /\ UNCHANGED <<state, epoch, liveChildren, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, serverStopped>>

\* A draining worker finishes exiting cleanly (or is force-killed).
FinishDrain(s) ==
  /\ state[s] = "Draining"
  /\ IF ~serverStopping /\ pendingGen[s] /= 0 /\ epoch[s] < MaxEpoch THEN
       LET nextE == epoch[s] + 1 IN
       /\ state' = [state EXCEPT ![s] = "Starting"]
       /\ epoch' = [epoch EXCEPT ![s] = nextE]
       /\ liveChildren' = [liveChildren EXCEPT ![s] = {nextE}]
       /\ workerGen' = [workerGen EXCEPT ![s] = pendingGen[s]]
       /\ pendingGen' = [pendingGen EXCEPT ![s] = 0]
       /\ activeTools' = [activeTools EXCEPT ![s] = 0]
       /\ UNCHANGED <<demand, attempts, serverStopping, serverStopped, appends>>
     ELSE
       /\ state' = [state EXCEPT ![s] = "Stopped"]
       /\ liveChildren' = [liveChildren EXCEPT ![s] = {}]
       /\ pendingGen' = [pendingGen EXCEPT ![s] = 0]
       /\ activeTools' = [activeTools EXCEPT ![s] = 0]
       /\ UNCHANGED <<epoch, demand, workerGen, attempts, serverStopping, serverStopped, appends>>

\* Unexpected crash of a Starting or Ready worker.
Crash(s) ==
  /\ ~serverStopping
  /\ state[s] \in {"Starting", "Ready"}
  /\ LET nextAttempts == attempts[s] + 1 IN
     /\ liveChildren' = [liveChildren EXCEPT ![s] = {}]
     /\ activeTools' = [activeTools EXCEPT ![s] = 0]
     /\ attempts' = [attempts EXCEPT ![s] = nextAttempts]
     /\ IF SAFE_CRASH_BUDGET THEN
          state' = [state EXCEPT ![s] = IF nextAttempts >= MaxCrashBudget THEN "Exhausted" ELSE "Crashed"]
        ELSE
          state' = [state EXCEPT ![s] = "Crashed"]
     /\ UNCHANGED <<epoch, demand, workerGen, pendingGen, serverStopping, serverStopped, appends>>

\* Explicit operator retry resets crash budget and spawns a new epoch.
ExplicitRetry(s, g) ==
  /\ ~serverStopping
  /\ ~serverStopped
  /\ g \in Gens
  /\ state[s] \in {"Exhausted", "Crashed"}
  /\ epoch[s] < MaxEpoch
  /\ LET nextE == epoch[s] + 1 IN
     /\ state' = [state EXCEPT ![s] = "Starting"]
     /\ epoch' = [epoch EXCEPT ![s] = nextE]
     /\ liveChildren' = [liveChildren EXCEPT ![s] = {nextE}]
     /\ workerGen' = [workerGen EXCEPT ![s] = g]
     /\ pendingGen' = [pendingGen EXCEPT ![s] = 0]
     /\ attempts' = [attempts EXCEPT ![s] = 0]
     /\ UNCHANGED <<demand, activeTools, serverStopping, serverStopped, appends>>

\* Server begins shutdown: drains all live workers.
ServerStop ==
  /\ ~serverStopping
  /\ ~serverStopped
  /\ serverStopping' = TRUE
  /\ state' = [s \in Sessions |-> IF state[s] \in {"Starting", "Ready"} THEN "Draining" ELSE state[s]]
  /\ pendingGen' = [s \in Sessions |-> 0]
  /\ UNCHANGED <<epoch, liveChildren, demand, activeTools, workerGen, attempts, serverStopped, appends>>

\* Server completes stop (with SIGTERM -> SIGKILL reaping when SAFE_REAP_ON_STOP is TRUE).
CompleteStop ==
  /\ serverStopping
  /\ ~serverStopped
  /\ serverStopped' = TRUE
  /\ IF SAFE_REAP_ON_STOP THEN
       /\ liveChildren' = [s \in Sessions |-> {}]
       /\ state' = [s \in Sessions |-> IF state[s] \in {"Starting", "Ready", "Draining"} THEN "Stopped" ELSE state[s]]
     ELSE
       /\ UNCHANGED <<liveChildren, state>>
  /\ UNCHANGED <<epoch, demand, activeTools, workerGen, pendingGen, attempts, serverStopping, appends>>

Next ==
  \/ \E s \in Sessions, g \in Gens : Ensure(s, g)
  \/ \E s \in Sessions : HandshakeReady(s)
  \/ \E s \in Sessions : DropDemand(s)
  \/ \E s \in Sessions : StartTool(s)
  \/ \E s \in Sessions : EndTool(s)
  \/ \E s \in Sessions : IdleTimeout(s)
  \/ \E s \in Sessions, e \in Epochs : AttemptAppend(s, e)
  \/ \E s \in Sessions : FinishDrain(s)
  \/ \E s \in Sessions : Crash(s)
  \/ \E s \in Sessions, g \in Gens : ExplicitRetry(s, g)
  \/ ServerStop
  \/ CompleteStop

Spec == Init /\ [][Next]_vars

\* Invariants
InvOneLiveEpochPerSession ==
  \A s \in Sessions : Cardinality(liveChildren[s]) <= 1

InvSupersededCannotAppend ==
  \A a \in appends : ~a.superseded

InvCrashBudgetBounded ==
  \A s \in Sessions :
    /\ attempts[s] <= MaxCrashBudget
    /\ (attempts[s] = MaxCrashBudget => state[s] = "Exhausted")

InvZeroOrphansAfterStop ==
  serverStopped => \A s \in Sessions : liveChildren[s] = {}

=============================================================================
