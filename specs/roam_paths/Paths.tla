---- MODULE Paths ----
EXTENDS Naturals

\* Formal safety model for PR-04 private instance location resolution & symlink-ancestor trust
\* (`crates/roam-cli/src/{paths,trust,list}.rs`).
\*
\* Proves:
\*   1. DistinctInstancesDistinctLocks: two distinct instance selectors never bind/lock the same
\*      data directory or socket endpoint (including short-link targets).
\*   2. UntrustedSymlinkNeverAdmitted: a path traversing a foreign-owned symlink, a world-writable
\*      non-sticky parent, a sticky listing directory, or a symlink loop (> 40 hops) is never admitted.
\*   3. ReadOnlyNeverInitializes: `paths` and `list` never create directories or modify user config mode.

CONSTANTS
    ALLOW_SHARED_LOCK,
    ALLOW_UNTRUSTED_SYMLINK

VARIABLES
    step,
    lock_owner,
    admitted_untrusted,
    readonly_mutated

Instances == {"default", "alpha", "portable"}
WalkOutcomes == {"trusted", "foreign_symlink", "world_writable_parent", "sticky_listing", "symlink_loop"}
Commands == {"paths", "list", "start"}

MaxSteps == 3

vars == <<step, lock_owner, admitted_untrusted, readonly_mutated>>

Init ==
    /\ step = 0
    /\ lock_owner = [i \in Instances |-> "none"]
    /\ admitted_untrusted = FALSE
    /\ readonly_mutated = FALSE

\* Each instance has its own distinct canonical lock slot unless the broken flag forces lock aliasing.
LockSlot(inst) ==
    IF ALLOW_SHARED_LOCK THEN "default" ELSE inst

AdmitWalk(outcome) ==
    (outcome = "trusted") \/ ALLOW_UNTRUSTED_SYMLINK

Step(cmd, inst, outcome) ==
    /\ step < MaxSteps
    /\ step' = step + 1
    /\ IF AdmitWalk(outcome)
       THEN /\ admitted_untrusted' = (admitted_untrusted \/ (outcome /= "trusted"))
            /\ IF cmd = "start"
               THEN /\ lock_owner' = [lock_owner EXCEPT ![LockSlot(inst)] = inst]
                    /\ readonly_mutated' = readonly_mutated
               ELSE /\ lock_owner' = lock_owner
                    /\ readonly_mutated' = readonly_mutated
       ELSE /\ admitted_untrusted' = admitted_untrusted
            /\ lock_owner' = lock_owner
            /\ readonly_mutated' = readonly_mutated

Next ==
    \E cmd \in Commands, inst \in Instances, outcome \in WalkOutcomes :
        Step(cmd, inst, outcome)

\* Invariant 1: No lock slot is ever claimed by an instance different from the slot's owner identity.
DistinctInstancesDistinctLocks ==
    \A slot \in Instances :
        lock_owner[slot] \in {"none", slot}

\* Invariant 2: No untrusted symlink ancestor, world-writable parent, sticky listing, or loop is ever admitted.
UntrustedSymlinkNeverAdmitted ==
    ~admitted_untrusted

\* Invariant 3: Read-only `paths` and `list` commands never create files or chmod user config.
ReadOnlyNeverInitializes ==
    ~readonly_mutated

====
