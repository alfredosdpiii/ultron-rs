---- MODULE Machine ----
EXTENDS FiniteSets

CONSTANTS
    Leases,
    Procs,
    Watches,
    Paths,
    ProtectedPaths,
    ALLOW_EXEC_WITHOUT_WORK,
    SKIP_KILL_ON_REVOKE,
    LEAVE_ORPHAN_WATCH,
    EXPOSE_PROTECTED_PATH

Audiences == {"agent", "person"}
Ticks == {"none", "read", "use", "work"}

VARIABLES
    leaseLive,
    leaseAudience,
    leaseTick,
    activeProcs,
    activeWatches,
    exposedPaths,
    execAuthorizedWithoutWork

vars == <<leaseLive, leaseAudience, leaseTick, activeProcs, activeWatches, exposedPaths, execAuthorizedWithoutWork>>

HasWork(aud, tick) ==
    \/ (aud = "agent" /\ tick = "work")
    \/ (aud = "person" /\ tick = "use")

HasRead(aud, tick) ==
    \/ HasWork(aud, tick)
    \/ (aud = "person" /\ tick = "read")

Init ==
    /\ leaseLive = [l \in Leases |-> FALSE]
    /\ leaseAudience = [l \in Leases |-> "agent"]
    /\ leaseTick = [l \in Leases |-> "none"]
    /\ activeProcs = {}
    /\ activeWatches = {}
    /\ exposedPaths = {}
    /\ execAuthorizedWithoutWork = FALSE

GrantLease(l, aud, tick) ==
    /\ l \in Leases
    /\ ~leaseLive[l]
    /\ aud \in Audiences
    /\ tick \in Ticks
    /\ leaseLive' = [leaseLive EXCEPT ![l] = TRUE]
    /\ leaseAudience' = [leaseAudience EXCEPT ![l] = aud]
    /\ leaseTick' = [leaseTick EXCEPT ![l] = tick]
    /\ UNCHANGED <<activeProcs, activeWatches, exposedPaths, execAuthorizedWithoutWork>>

SpawnProcess(l, p) ==
    /\ l \in Leases
    /\ p \in Procs
    /\ leaseLive[l]
    /\ ~\E x \in activeProcs : x.proc = p
    /\ \/ HasWork(leaseAudience[l], leaseTick[l])
       \/ ALLOW_EXEC_WITHOUT_WORK
    /\ activeProcs' = activeProcs \cup {[lease |-> l, proc |-> p]}
    /\ execAuthorizedWithoutWork' =
        IF ~HasWork(leaseAudience[l], leaseTick[l])
        THEN TRUE
        ELSE execAuthorizedWithoutWork
    /\ UNCHANGED <<leaseLive, leaseAudience, leaseTick, activeWatches, exposedPaths>>

ExitProcess(entry) ==
    /\ entry \in activeProcs
    /\ activeProcs' = activeProcs \ {entry}
    /\ UNCHANGED <<leaseLive, leaseAudience, leaseTick, activeWatches, exposedPaths, execAuthorizedWithoutWork>>

RegisterWatch(l, w, path) ==
    /\ l \in Leases
    /\ w \in Watches
    /\ path \in Paths
    /\ leaseLive[l]
    /\ HasRead(leaseAudience[l], leaseTick[l])
    /\ ~\E x \in activeWatches : x.watch = w
    /\ \/ path \notin ProtectedPaths
       \/ EXPOSE_PROTECTED_PATH
    /\ activeWatches' = activeWatches \cup {[lease |-> l, watch |-> w]}
    /\ exposedPaths' = exposedPaths \cup {path}
    /\ UNCHANGED <<leaseLive, leaseAudience, leaseTick, activeProcs, execAuthorizedWithoutWork>>

ReadPath(l, path) ==
    /\ l \in Leases
    /\ path \in Paths
    /\ leaseLive[l]
    /\ HasRead(leaseAudience[l], leaseTick[l])
    /\ \/ path \notin ProtectedPaths
       \/ EXPOSE_PROTECTED_PATH
    /\ exposedPaths' = exposedPaths \cup {path}
    /\ UNCHANGED <<leaseLive, leaseAudience, leaseTick, activeProcs, activeWatches, execAuthorizedWithoutWork>>

RevokeLease(l) ==
    /\ l \in Leases
    /\ leaseLive[l]
    /\ leaseLive' = [leaseLive EXCEPT ![l] = FALSE]
    /\ activeProcs' =
        IF SKIP_KILL_ON_REVOKE
        THEN activeProcs
        ELSE {x \in activeProcs : x.lease # l}
    /\ activeWatches' =
        IF LEAVE_ORPHAN_WATCH
        THEN activeWatches
        ELSE {x \in activeWatches : x.lease # l}
    /\ UNCHANGED <<leaseAudience, leaseTick, exposedPaths, execAuthorizedWithoutWork>>

Next ==
    \/ \E l \in Leases, aud \in Audiences, tick \in Ticks : GrantLease(l, aud, tick)
    \/ \E l \in Leases, p \in Procs : SpawnProcess(l, p)
    \/ \E entry \in activeProcs : ExitProcess(entry)
    \/ \E l \in Leases, w \in Watches, path \in Paths : RegisterWatch(l, w, path)
    \/ \E l \in Leases, path \in Paths : ReadPath(l, path)
    \/ \E l \in Leases : RevokeLease(l)

Spec == Init /\ [][Next]_vars

InvWorkRequiredForExec ==
    ~execAuthorizedWithoutWork

InvRevokeKillsProcesses ==
    \A x \in activeProcs : leaseLive[x.lease]

InvWatchOwnedByLiveLease ==
    \A x \in activeWatches : leaseLive[x.lease]

InvProtectedPathsHidden ==
    exposedPaths \cap ProtectedPaths = {}

====
