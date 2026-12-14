---- MODULE delegation_cancel ----
\* RLM subagent spawn/cancel tree propagation, depth allowance, and usage-ledger task slot reservations.
\*
\* Code (names a reviewer can open):
\*   crates/delegation/src/host/spawn.rs    Delegation::spawn (check_spawn_allowance, unlocked new_worktree,
\*                                          admit_child_task, launch_spawned_child)
\*   crates/delegation/src/host/merge.rs    Delegation::cancel (end(id, cancelled), then collect tasks with
\*                                          parent_id == Some(id) && outcome.is_none() and cancel each)
\*   crates/delegation/src/agents/mod.rs    Agents::spawn (reserve_task_slot, journal.admit without checking
\*                                          whether parent is already finishing/aborted/ended)
\*   crates/delegation/src/agents/lifecycle.rs Agents::cancel (mark finishing, abort, commit, then cascade children)
\*   crates/delegation/src/usage.rs         UsageLedger::reserve (check max_admitted_tasks), settle
\*
\* Modeled bug in current code:
\*   Parent P is running and starts spawning child C. After check_spawn_allowance releases the state lock (while
\*   new_worktree runs git worktree add), Delegation::cancel(P) runs: it marks P aborted, lists P's existing
\*   unfinished children (empty!), and finishes. Then admit_child_task acquires state, checks ONLY state.closed
\*   (NEVER whether parent P is already finishing/ended/aborted!), admits C under aborted P, and launches C!
\*   Result: C runs as an orphaned live child whose parent is already aborted!
EXTENDS Naturals, FiniteSets

CONSTANTS
  \* FALSE models current admit_child_task & Agents::spawn (checks only state.closed, not parent status).
  \* TRUE models rejecting admission if parent (or any ancestor) is finishing, ended, or aborted.
  REJECT_CANCELLED_PARENT,
  \* TRUE models current check_spawn_allowance (enforces depth < MAX_DEPTH and allowance >= 1).
  \* FALSE is a broken variant that omits depth checking.
  ENFORCE_DEPTH,
  MAX_DEPTH,
  MAX_TASKS

Tasks == {"P", "C", "G"}
EndedStates == {"aborting", "aborted", "done"}

ParentOf(t) ==
  IF t = "P" THEN "root"
  ELSE IF t = "C" THEN "P"
  ELSE "C"

DepthOf(t) ==
  IF t = "P" THEN 1
  ELSE IF t = "C" THEN 2
  ELSE 3

VARIABLES
  \* Per-task lifecycle: "none", "preparing", "running", "aborting", "aborted", "done".
  status,
  \* Snapshot of children captured by cancel() after marking task aborted.
  cancelTargets,
  \* Open usage-ledger task reservations (subset of Tasks).
  reservations,
  \* Host closed flag.
  closed

vars == <<status, cancelTargets, reservations, closed>>

init ==
  /\ status = [t \in Tasks |-> IF t = "P" THEN "running" ELSE "none"]
  /\ cancelTargets = [t \in Tasks |-> {}]
  /\ reservations = {"P"}
  /\ closed = FALSE

BeginSpawn(t) ==
  /\ ~closed
  /\ status[t] = "none"
  /\ LET p == ParentOf(t)
         parentAlive == p = "root" \/ status[p] = "running"
         depthOk == ~ENFORCE_DEPTH \/ DepthOf(t) <= MAX_DEPTH
     IN /\ parentAlive
        /\ depthOk
        /\ status' = [status EXCEPT ![t] = "preparing"]
        /\ UNCHANGED <<cancelTargets, reservations, closed>>

AdmitSpawn(t) ==
  /\ status[t] = "preparing"
  /\ LET p == ParentOf(t)
         parentEnded == p # "root" /\ status[p] \in EndedStates
         slotsOk == Cardinality(reservations) < MAX_TASKS
     IN IF closed \/ ~slotsOk \/ (REJECT_CANCELLED_PARENT /\ parentEnded)
        THEN /\ status' = [status EXCEPT ![t] = "none"]
             /\ UNCHANGED <<cancelTargets, reservations, closed>>
        ELSE /\ status' = [status EXCEPT ![t] = "running"]
             /\ reservations' = reservations \cup {t}
             /\ UNCHANGED <<cancelTargets, closed>>

CompleteTask(t) ==
  /\ status[t] = "running"
  /\ status' = [status EXCEPT ![t] = "done"]
  /\ reservations' = reservations \ {t}
  /\ UNCHANGED <<cancelTargets, closed>>

BeginCancel(t) ==
  /\ status[t] = "running"
  /\ LET directChildren == {c \in Tasks : ParentOf(c) = t /\ status[c] = "running"}
     IN /\ status' = [status EXCEPT ![t] = "aborting"]
        /\ cancelTargets' = [cancelTargets EXCEPT ![t] = directChildren]
        /\ reservations' = reservations \ {t}
        /\ UNCHANGED closed

CascadeCancel(t) ==
  /\ status[t] = "aborting"
  /\ IF cancelTargets[t] = {}
     THEN /\ status' = [status EXCEPT ![t] = "aborted"]
          /\ UNCHANGED <<cancelTargets, reservations, closed>>
     ELSE \E c \in cancelTargets[t] :
            IF status[c] = "running"
            THEN LET grandChildren == {g \in Tasks : ParentOf(g) = c /\ status[g] = "running"}
                 IN /\ status' = [status EXCEPT ![c] = "aborting"]
                    /\ cancelTargets' = [cancelTargets EXCEPT ![t] = cancelTargets[t] \ {c}, ![c] = grandChildren]
                    /\ reservations' = reservations \ {c}
                    /\ UNCHANGED closed
            ELSE /\ cancelTargets' = [cancelTargets EXCEPT ![t] = cancelTargets[t] \ {c}]
                 /\ UNCHANGED <<status, reservations, closed>>

Next ==
  \E t \in Tasks :
    \/ BeginSpawn(t)
    \/ AdmitSpawn(t)
    \/ CompleteTask(t)
    \/ BeginCancel(t)
    \/ CascadeCancel(t)

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* Once a parent has finished cancelling ("aborted"), NO direct child may still be "running".
NoOrphanLiveChild ==
  \A c \in Tasks :
    (ParentOf(c) # "root" /\ status[ParentOf(c)] = "aborted") => status[c] # "running"

\* No running task ever exceeds MAX_DEPTH.
DepthBounded ==
  \A t \in Tasks : status[t] = "running" => DepthOf(t) <= MAX_DEPTH

\* Open task reservations never exceed MAX_TASKS and match running tasks.
ReservationsWithinLimit ==
  /\ Cardinality(reservations) <= MAX_TASKS
  /\ \A t \in Tasks : (t \in reservations) <=> (status[t] = "running")

\* An aborted parent holds no open task reservation.
AbortedParentSettled ==
  \A t \in Tasks : status[t] = "aborted" => t \notin reservations

====
