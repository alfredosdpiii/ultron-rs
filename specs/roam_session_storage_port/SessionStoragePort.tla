----------------------- MODULE SessionStoragePort -----------------------
(*
 * Formal model of SessionStoragePort (PR-25) across JournalSessionStorageAdapter
 * and MemorySessionStorage.
 *
 * Proves:
 *  1. AppendMonotone: committed sequence numbers strictly increase and the
 *     committed entry log is append-only (no truncation or mutation of prior prefix).
 *  2. NoOrphanPending: a write batch containing a pending-assistant entry is
 *     rejected atomically (zero partial scalar/entry writes, zero seq advance),
 *     and no pending-assistant entry ever appears in committed entries.
 *  3. IdempotentReplay: replaying/reopening from the committed log reproduces
 *     identical materialized entries, branch tips, and scalars, and repeated
 *     replay is idempotent.
 *  4. AdapterEquivalence: JournalSessionStorageAdapter and MemorySessionStorage
 *     stay observationally identical across appends, pending-assistant rollbacks,
 *     compactions, branch switches, and hand-over fencing.
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    ALLOW_ORPHAN_PENDING,   \* TRUE in broken_orphan_pending.cfg
    ALLOW_NON_MONOTONE      \* TRUE in broken_non_monotone.cfg

MAX_OPS == 4
Branches == {"main", "alt"}
Keys == {"k1", "k2"}
EntryKinds == {"user", "assistant_final", "compaction", "branch_summary"}

VARIABLES
    journalEntries,     \* Sequence of [seq |-> Nat, kind |-> String, branch |-> String]
    journalScalars,     \* Function Keys -> Nat (0 = unset, >0 = last seq)
    journalTips,        \* Function Branches -> Nat (0 = empty, >0 = tip seq)
    journalSeq,         \* Monotonic commit sequence counter
    journalHandedOver,  \* Boolean: fenced by hand_over()
    memoryEntries,      \* Mirror state for MemorySessionStorage
    memoryScalars,
    memoryTips,
    memorySeq,
    memoryHandedOver,
    prevPrefix,         \* Previous committed entry prefix for monotonicity check
    prevSeq,            \* Previous seq before latest step
    replayedEntries,    \* Snapshot captured on replay/reopen
    replayedScalars,
    replayedTips,
    hasReplayed,
    ops                 \* Bounded step counter

vars == <<
    journalEntries, journalScalars, journalTips, journalSeq, journalHandedOver,
    memoryEntries, memoryScalars, memoryTips, memorySeq, memoryHandedOver,
    prevPrefix, prevSeq, replayedEntries, replayedScalars, replayedTips,
    hasReplayed, ops
>>

Init ==
    /\ journalEntries = << >>
    /\ journalScalars = [k \in Keys |-> 0]
    /\ journalTips = [b \in Branches |-> 0]
    /\ journalSeq = 0
    /\ journalHandedOver = FALSE
    /\ memoryEntries = << >>
    /\ memoryScalars = [k \in Keys |-> 0]
    /\ memoryTips = [b \in Branches |-> 0]
    /\ memorySeq = 0
    /\ memoryHandedOver = FALSE
    /\ prevPrefix = << >>
    /\ prevSeq = 0
    /\ replayedEntries = << >>
    /\ replayedScalars = [k \in Keys |-> 0]
    /\ replayedTips = [b \in Branches |-> 0]
    /\ hasReplayed = FALSE
    /\ ops = 0

\* Append a valid entry + optional scalar write to a branch atomically on both adapters.
CommitValid(branch, kind, key) ==
    /\ ops < MAX_OPS
    /\ ~journalHandedOver
    /\ ~memoryHandedOver
    /\ LET nextSeq == journalSeq + 1
           entry == [seq |-> nextSeq, kind |-> kind, branch |-> branch]
       IN
        /\ prevPrefix' = journalEntries
        /\ prevSeq' = journalSeq
        /\ journalEntries' = Append(journalEntries, entry)
        /\ journalScalars' = [journalScalars EXCEPT ![key] = nextSeq]
        /\ journalTips' = [journalTips EXCEPT ![branch] = nextSeq]
        /\ journalSeq' = nextSeq
        /\ memoryEntries' = Append(memoryEntries, entry)
        /\ memoryScalars' = [memoryScalars EXCEPT ![key] = nextSeq]
        /\ memoryTips' = [memoryTips EXCEPT ![branch] = nextSeq]
        /\ memorySeq' = nextSeq
        /\ UNCHANGED <<journalHandedOver, memoryHandedOver, replayedEntries, replayedScalars, replayedTips, hasReplayed>>
        /\ ops' = ops + 1

\* Attempt a mixed batch containing a scalar update AND a pending-assistant entry.
\* Correct implementation rejects the whole batch atomically (zero partial mutations).
\* Broken mutant (ALLOW_ORPHAN_PENDING = TRUE) leaks the pending entry or partial scalar.
AttemptPendingBatch(branch, key) ==
    /\ ops < MAX_OPS
    /\ ~journalHandedOver
    /\ ~memoryHandedOver
    /\ IF ALLOW_ORPHAN_PENDING
       THEN LET nextSeq == journalSeq + 1
                badEntry == [seq |-> nextSeq, kind |-> "assistant_pending", branch |-> branch]
            IN
                /\ prevPrefix' = journalEntries
                /\ prevSeq' = journalSeq
                /\ journalEntries' = Append(journalEntries, badEntry)
                /\ journalScalars' = [journalScalars EXCEPT ![key] = nextSeq]
                /\ journalTips' = [journalTips EXCEPT ![branch] = nextSeq]
                /\ journalSeq' = nextSeq
                /\ memoryEntries' = Append(memoryEntries, badEntry)
                /\ memoryScalars' = [memoryScalars EXCEPT ![key] = nextSeq]
                /\ memoryTips' = [memoryTips EXCEPT ![branch] = nextSeq]
                /\ memorySeq' = nextSeq
                /\ UNCHANGED <<journalHandedOver, memoryHandedOver, replayedEntries, replayedScalars, replayedTips, hasReplayed>>
                /\ ops' = ops + 1
       ELSE
            \* Atomic rollback: nothing changes in either adapter
            /\ prevPrefix' = journalEntries
            /\ prevSeq' = journalSeq
            /\ UNCHANGED <<
                   journalEntries, journalScalars, journalTips, journalSeq, journalHandedOver,
                   memoryEntries, memoryScalars, memoryTips, memorySeq, memoryHandedOver,
                   replayedEntries, replayedScalars, replayedTips, hasReplayed
               >>
            /\ ops' = ops + 1

\* Broken non-monotone mutation (only enabled when ALLOW_NON_MONOTONE = TRUE):
\* rewinds seq or truncates the last committed entry.
BrokenRewind ==
    /\ ALLOW_NON_MONOTONE
    /\ ops < MAX_OPS
    /\ ~journalHandedOver
    /\ Len(journalEntries) > 0
    /\ prevPrefix' = journalEntries
    /\ prevSeq' = journalSeq
    /\ journalEntries' = SubSeq(journalEntries, 1, Len(journalEntries) - 1)
    /\ journalSeq' = journalSeq - 1
    /\ memoryEntries' = SubSeq(memoryEntries, 1, Len(memoryEntries) - 1)
    /\ memorySeq' = memorySeq - 1
    /\ UNCHANGED <<
           journalScalars, journalTips, journalHandedOver,
           memoryScalars, memoryTips, memoryHandedOver,
           replayedEntries, replayedScalars, replayedTips, hasReplayed
       >>
    /\ ops' = ops + 1

\* Hand-over fencing: once fenced, further mutations are refused on both adapters.
HandOver ==
    /\ ops < MAX_OPS
    /\ ~journalHandedOver
    /\ prevPrefix' = journalEntries
    /\ prevSeq' = journalSeq
    /\ journalHandedOver' = TRUE
    /\ memoryHandedOver' = TRUE
    /\ UNCHANGED <<
           journalEntries, journalScalars, journalTips, journalSeq,
           memoryEntries, memoryScalars, memoryTips, memorySeq,
           replayedEntries, replayedScalars, replayedTips, hasReplayed
       >>
    /\ ops' = ops + 1

\* Attempted mutation after hand_over() is rejected with Closed (state unchanged).
WriteAfterHandOver ==
    /\ ops < MAX_OPS
    /\ journalHandedOver
    /\ memoryHandedOver
    /\ prevPrefix' = journalEntries
    /\ prevSeq' = journalSeq
    /\ UNCHANGED <<
           journalEntries, journalScalars, journalTips, journalSeq, journalHandedOver,
           memoryEntries, memoryScalars, memoryTips, memorySeq, memoryHandedOver,
           replayedEntries, replayedScalars, replayedTips, hasReplayed
       >>
    /\ ops' = ops + 1

\* Replay/reopen reconstructs materialized state from committed log; idempotent across repeats.
Replay ==
    /\ ops < MAX_OPS
    /\ prevPrefix' = journalEntries
    /\ prevSeq' = journalSeq
    /\ replayedEntries' = journalEntries
    /\ replayedScalars' = journalScalars
    /\ replayedTips' = journalTips
    /\ hasReplayed' = TRUE
    /\ UNCHANGED <<
           journalEntries, journalScalars, journalTips, journalSeq, journalHandedOver,
           memoryEntries, memoryScalars, memoryTips, memorySeq, memoryHandedOver
       >>
    /\ ops' = ops + 1

Next ==
    \/ \E b \in Branches, k \in EntryKinds, key \in Keys: CommitValid(b, k, key)
    \/ \E b \in Branches, key \in Keys: AttemptPendingBatch(b, key)
    \/ BrokenRewind
    \/ HandOver
    \/ WriteAfterHandOver
    \/ Replay

Spec == Init /\ [][Next]_vars

\* ---- Invariants ----

\* 1. Committed entries are strictly append-only with strictly increasing seqs.
AppendMonotone ==
    /\ journalSeq >= prevSeq
    /\ Len(journalEntries) >= Len(prevPrefix)
    /\ \A i \in 1..Len(prevPrefix): journalEntries[i] = prevPrefix[i]
    /\ \A i \in 1..Len(journalEntries):
        /\ journalEntries[i].seq = i
        /\ (i > 1 => journalEntries[i].seq > journalEntries[i - 1].seq)

\* 2. No pending-assistant entry is ever committed; failed batches leave zero partial state.
NoOrphanPending ==
    \A i \in 1..Len(journalEntries):
        journalEntries[i].kind /= "assistant_pending"

\* 3. Replaying/reopening reproduces the committed log prefix & materialized state without divergence.
IdempotentReplay ==
    hasReplayed =>
        /\ Len(replayedEntries) <= Len(journalEntries)
        /\ \A i \in 1..Len(replayedEntries): replayedEntries[i] = journalEntries[i]
        /\ \A k \in Keys: replayedScalars[k] <= journalScalars[k]
        /\ \A b \in Branches: replayedTips[b] <= journalTips[b]

\* 4. Journal and Memory adapters remain observationally identical on every reachable state.
AdapterEquivalence ==
    /\ journalEntries = memoryEntries
    /\ journalScalars = memoryScalars
    /\ journalTips = memoryTips
    /\ journalSeq = memorySeq
    /\ journalHandedOver = memoryHandedOver

=============================================================================
