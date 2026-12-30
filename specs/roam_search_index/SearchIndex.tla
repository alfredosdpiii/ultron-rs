---- MODULE SearchIndex ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Sessions,
    Callers,
    MaxSeq,
    ALLOW_UNAUTHORIZED_HIT,
    ALLOW_SOURCE_MUTATION,
    ALLOW_PARTIAL_REBUILD,
    ALLOW_WATERMARK_AHEAD

VARIABLES
    sourceSeq,
    sourceMutated,
    allowed,
    watermark,
    indexEntries,
    rebuilding,
    stagingWatermark,
    livePartial,
    unauthorizedDelivered

vars == <<sourceSeq, sourceMutated, allowed, watermark, indexEntries, rebuilding, stagingWatermark, livePartial, unauthorizedDelivered>>

Init ==
    /\ sourceSeq = [s \in Sessions |-> 0]
    /\ sourceMutated = FALSE
    /\ allowed = [c \in Callers |-> [s \in Sessions |-> (c = "alice" /\ s = "s1") \/ (c = "bob" /\ s = "s2")]]
    /\ watermark = [s \in Sessions |-> 0]
    /\ indexEntries = [s \in Sessions |-> {}]
    /\ rebuilding = FALSE
    /\ stagingWatermark = [s \in Sessions |-> 0]
    /\ livePartial = FALSE
    /\ unauthorizedDelivered = FALSE

CommitSource(s) ==
    /\ sourceSeq[s] < MaxSeq
    /\ sourceSeq' = [sourceSeq EXCEPT ![s] = @ + 1]
    /\ UNCHANGED <<sourceMutated, allowed, watermark, indexEntries, rebuilding, stagingWatermark, livePartial, unauthorizedDelivered>>

ToggleAccess(c, s) ==
    /\ allowed' = [allowed EXCEPT ![c][s] = ~@]
    /\ UNCHANGED <<sourceSeq, sourceMutated, watermark, indexEntries, rebuilding, stagingWatermark, livePartial, unauthorizedDelivered>>

SyncIncremental(s) ==
    /\ ~rebuilding
    /\ \/ /\ watermark[s] < sourceSeq[s]
          /\ watermark' = [watermark EXCEPT ![s] = sourceSeq[s]]
          /\ indexEntries' = [indexEntries EXCEPT ![s] = 1..sourceSeq[s]]
          /\ sourceMutated' = (IF ALLOW_SOURCE_MUTATION THEN TRUE ELSE sourceMutated)
       \/ /\ ALLOW_WATERMARK_AHEAD
          /\ watermark[s] <= sourceSeq[s]
          /\ watermark' = [watermark EXCEPT ![s] = sourceSeq[s] + 1]
          /\ indexEntries' = indexEntries
          /\ sourceMutated' = sourceMutated
    /\ UNCHANGED <<sourceSeq, allowed, rebuilding, stagingWatermark, livePartial, unauthorizedDelivered>>

StartRebuild ==
    /\ ~rebuilding
    /\ rebuilding' = TRUE
    /\ stagingWatermark' = [s \in Sessions |-> 0]
    /\ livePartial' = (IF ALLOW_PARTIAL_REBUILD THEN TRUE ELSE livePartial)
    /\ UNCHANGED <<sourceSeq, sourceMutated, allowed, watermark, indexEntries, unauthorizedDelivered>>

AbortRebuild ==
    /\ rebuilding
    /\ rebuilding' = FALSE
    /\ stagingWatermark' = [s \in Sessions |-> 0]
    /\ UNCHANGED <<sourceSeq, sourceMutated, allowed, watermark, indexEntries, livePartial, unauthorizedDelivered>>

CommitRebuild ==
    /\ rebuilding
    /\ rebuilding' = FALSE
    /\ stagingWatermark' = [s \in Sessions |-> sourceSeq[s]]
    /\ watermark' = [s \in Sessions |-> sourceSeq[s]]
    /\ indexEntries' = [s \in Sessions |-> IF sourceSeq[s] = 0 THEN {} ELSE 1..sourceSeq[s]]
    /\ UNCHANGED <<sourceSeq, sourceMutated, allowed, livePartial, unauthorizedDelivered>>

DeliverSearch(c) ==
    \E delivered \in SUBSET Sessions :
        /\ \A s \in delivered : indexEntries[s] # {}
        /\ \/ /\ \A s \in delivered : allowed[c][s]
              /\ unauthorizedDelivered' = unauthorizedDelivered
           \/ /\ ALLOW_UNAUTHORIZED_HIT
              /\ \E s \in delivered : ~allowed[c][s]
              /\ unauthorizedDelivered' = TRUE
        /\ UNCHANGED <<sourceSeq, sourceMutated, allowed, watermark, indexEntries, rebuilding, stagingWatermark, livePartial>>

Next ==
    \/ \E s \in Sessions : CommitSource(s)
    \/ \E c \in Callers, s \in Sessions : ToggleAccess(c, s)
    \/ \E s \in Sessions : SyncIncremental(s)
    \/ StartRebuild
    \/ AbortRebuild
    \/ CommitRebuild
    \/ \E c \in Callers : DeliverSearch(c)

Spec == Init /\ [][Next]_vars

InvAuthorizedHitsOnly == ~unauthorizedDelivered
InvNoSourceHistoryMutation == ~sourceMutated
InvAtomicRebuildComplete == ~livePartial
InvWatermarkMonotonic == \A s \in Sessions : watermark[s] <= sourceSeq[s]

====
