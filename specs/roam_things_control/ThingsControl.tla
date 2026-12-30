---- MODULE ThingsControl ----
EXTENDS Naturals

\* Formal model of PR-12 Things control-plane invariants:
\*   1. InvSingleSettlement: a request settles at most once across concurrent approve/decline/withdraw/expire,
\*      and approving an outside session elevation atomically flips the asking session Private.
\*   2. InvDeadlineExpiry: no answer/decline settles a request once now >= Deadline.
\*   3. InvPolicyLockDominance: a locked parent workspace policy strictly dominates descendants
\*      (children cannot override it, and pushing a parent lock clears weaker child overrides).
\*   4. InvMovePreviewApplyAtomicity: workspace moves are always cycle-free and atomically purge
\*      outside workspace-managed group uses in the same commit as the parent update.

CONSTANTS
    ALLOW_DOUBLE_SETTLE,
    SKIP_DEADLINE_CHECK,
    SKIP_LOCK_DOMINANCE,
    ALLOW_CYCLE_OR_PARTIAL_MOVE

VARIABLES
    now,
    reqState,
    reqSettleCount,
    answeredAfterDeadline,
    sessionPrivate,
    outsideElevationLive,
    parentLocked,
    parentVal,
    childVal,
    parentOfA,
    parentOfB,
    staleOutsideGroupUse

vars == <<
    now,
    reqState,
    reqSettleCount,
    answeredAfterDeadline,
    sessionPrivate,
    outsideElevationLive,
    parentLocked,
    parentVal,
    childVal,
    parentOfA,
    parentOfB,
    staleOutsideGroupUse
>>

Deadline == 1
PolicyVals == {"strict", "relaxed"}

Init ==
    /\ now = 0
    /\ reqState = "open"
    /\ reqSettleCount = 0
    /\ answeredAfterDeadline = FALSE
    /\ sessionPrivate = FALSE
    /\ outsideElevationLive = FALSE
    /\ parentLocked = FALSE
    /\ parentVal = "strict"
    /\ childVal = "none"
    /\ parentOfA = "Pi"
    /\ parentOfB = "A"
    /\ staleOutsideGroupUse = FALSE

\* --- Clock tick ---
Tick ==
    /\ now < 2
    /\ now' = now + 1
    /\ UNCHANGED <<reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentLocked, parentVal, childVal, parentOfA, parentOfB, staleOutsideGroupUse>>

\* --- Request single-settlement + deadline + elevation atomic Private ---
ApproveElevation ==
    /\ (reqState = "open" \/ ALLOW_DOUBLE_SETTLE)
    /\ (now < Deadline \/ SKIP_DEADLINE_CHECK)
    /\ reqSettleCount < 2
    /\ reqState' = "approved"
    /\ reqSettleCount' = reqSettleCount + 1
    /\ answeredAfterDeadline' = (answeredAfterDeadline \/ now >= Deadline)
    /\ outsideElevationLive' = TRUE
    /\ sessionPrivate' = TRUE
    /\ UNCHANGED <<now, parentLocked, parentVal, childVal, parentOfA, parentOfB, staleOutsideGroupUse>>

DeclineRequest ==
    /\ (reqState = "open" \/ ALLOW_DOUBLE_SETTLE)
    /\ (now < Deadline \/ SKIP_DEADLINE_CHECK)
    /\ reqSettleCount < 2
    /\ reqState' = "declined"
    /\ reqSettleCount' = reqSettleCount + 1
    /\ answeredAfterDeadline' = (answeredAfterDeadline \/ now >= Deadline)
    /\ UNCHANGED <<now, sessionPrivate, outsideElevationLive, parentLocked, parentVal, childVal,
                   parentOfA, parentOfB, staleOutsideGroupUse>>

WithdrawRequest ==
    /\ (reqState = "open" \/ ALLOW_DOUBLE_SETTLE)
    /\ (now < Deadline \/ SKIP_DEADLINE_CHECK)
    /\ reqSettleCount < 2
    /\ reqState' = "withdrawn"
    /\ reqSettleCount' = reqSettleCount + 1
    /\ UNCHANGED <<now, answeredAfterDeadline, sessionPrivate, outsideElevationLive, parentLocked,
                   parentVal, childVal, parentOfA, parentOfB, staleOutsideGroupUse>>

ExpireRequest ==
    /\ now >= Deadline
    /\ (reqState = "open" \/ ALLOW_DOUBLE_SETTLE)
    /\ reqSettleCount < 2
    /\ reqState' = "expired"
    /\ reqSettleCount' = reqSettleCount + 1
    /\ UNCHANGED <<now, answeredAfterDeadline, sessionPrivate, outsideElevationLive, parentLocked,
                   parentVal, childVal, parentOfA, parentOfB, staleOutsideGroupUse>>

\* --- Policy lock dominance & downward propagation ---
PushParentLock(v) ==
    /\ v \in PolicyVals
    /\ parentLocked' = TRUE
    /\ parentVal' = v
    /\ childVal' = IF SKIP_LOCK_DOMINANCE THEN childVal ELSE "none"
    /\ UNCHANGED <<now, reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentOfA, parentOfB, staleOutsideGroupUse>>

ReleaseParentLock ==
    /\ parentLocked
    /\ parentLocked' = FALSE
    /\ UNCHANGED <<now, reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentVal, childVal, parentOfA, parentOfB, staleOutsideGroupUse>>

ChildSetPolicy(v) ==
    /\ v \in PolicyVals
    /\ (~parentLocked \/ SKIP_LOCK_DOMINANCE)
    /\ childVal' = v
    /\ UNCHANGED <<now, reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentLocked, parentVal, parentOfA, parentOfB, staleOutsideGroupUse>>

\* --- Cycle-free atomic workspace moves ---
MoveBToPi ==
    /\ parentOfB = "A"
    /\ parentOfB' = "Pi"
    /\ staleOutsideGroupUse' = IF ALLOW_CYCLE_OR_PARTIAL_MOVE THEN TRUE ELSE FALSE
    /\ UNCHANGED <<now, reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentLocked, parentVal, childVal, parentOfA>>

MoveAToB ==
    /\ parentOfA = "Pi"
    /\ (parentOfB /= "A" \/ ALLOW_CYCLE_OR_PARTIAL_MOVE)
    /\ parentOfA' = "B"
    /\ staleOutsideGroupUse' = FALSE
    /\ UNCHANGED <<now, reqState, reqSettleCount, answeredAfterDeadline, sessionPrivate, outsideElevationLive,
                   parentLocked, parentVal, childVal, parentOfB>>

Next ==
    \/ Tick
    \/ ApproveElevation
    \/ DeclineRequest
    \/ WithdrawRequest
    \/ ExpireRequest
    \/ \E v \in PolicyVals : PushParentLock(v)
    \/ ReleaseParentLock
    \/ \E v \in PolicyVals : ChildSetPolicy(v)
    \/ MoveBToPi
    \/ MoveAToB

Spec == Init /\ [][Next]_vars

\* --- Safety Invariants ---

InvSingleSettlement ==
    /\ reqSettleCount <= 1
    /\ (reqState = "open" <=> reqSettleCount = 0)
    /\ (outsideElevationLive => sessionPrivate)

InvDeadlineExpiry ==
    ~answeredAfterDeadline

InvPolicyLockDominance ==
    parentLocked => (childVal = "none" \/ childVal = parentVal)

HasCycle ==
    \/ parentOfA = "A"
    \/ parentOfB = "B"
    \/ (parentOfA = "B" /\ parentOfB = "A")

InvMovePreviewApplyAtomicity ==
    /\ ~HasCycle
    /\ ~staleOutsideGroupUse

====
