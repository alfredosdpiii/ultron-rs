---------------------------- MODULE Subagents ----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
  Parents,
  Children,
  Caps,
  MaxDepth,
  MaxConcurrency,
  MaxEpoch,
  ALLOW_AUTHORITY_ESCALATION,
  ALLOW_DEPTH_CONCURRENCY_OVERFLOW,
  ALLOW_ORPHAN_ON_CANCEL,
  ALLOW_NON_IDEMPOTENT_COLLECT

VARIABLES
  parentActive,
  parentEpoch,
  parentGrants,
  childState,
  childParent,
  childDepth,
  childGrants,
  childEpoch,
  childResult,
  collectedResult

vars == <<
  parentActive,
  parentEpoch,
  parentGrants,
  childState,
  childParent,
  childDepth,
  childGrants,
  childEpoch,
  childResult,
  collectedResult
>>

NoParent == "none"
States == {"idle", "active", "done", "err", "timeout", "stopped"}
TerminalStates == {"done", "err", "timeout", "stopped"}

RunningForParent(p) ==
  { c \in Children : childState[c] = "active" /\ childParent[c] = p }

Init ==
  /\ parentActive = [p \in Parents |-> TRUE]
  /\ parentEpoch = [p \in Parents |-> 1]
  /\ parentGrants = [p \in Parents |-> Caps \ {"net"}]
  /\ childState = [c \in Children |-> "idle"]
  /\ childParent = [c \in Children |-> NoParent]
  /\ childDepth = [c \in Children |-> 0]
  /\ childGrants = [c \in Children |-> {}]
  /\ childEpoch = [c \in Children |-> 0]
  /\ childResult = [c \in Children |-> 0]
  /\ collectedResult = [c \in Children |-> 0]

TypeOK ==
  /\ parentActive \in [Parents -> BOOLEAN]
  /\ parentEpoch \in [Parents -> 1..MaxEpoch]
  /\ parentGrants \in [Parents -> SUBSET Caps]
  /\ childState \in [Children -> States]
  /\ childParent \in [Children -> Parents \cup {NoParent}]
  /\ childDepth \in [Children -> 0..(MaxDepth + 1)]
  /\ childGrants \in [Children -> SUBSET Caps]
  /\ childEpoch \in [Children -> 0..MaxEpoch]
  /\ childResult \in [Children -> 0..2]
  /\ collectedResult \in [Children -> 0..2]

StartChild(p, c, depth, grants) ==
  /\ parentActive[p]
  /\ childState[c] = "idle"
  /\ (ALLOW_DEPTH_CONCURRENCY_OVERFLOW \/ (depth <= MaxDepth /\ Cardinality(RunningForParent(p)) < MaxConcurrency))
  /\ (ALLOW_AUTHORITY_ESCALATION \/ (grants \subseteq parentGrants[p]))
  /\ childState' = [childState EXCEPT ![c] = "active"]
  /\ childParent' = [childParent EXCEPT ![c] = p]
  /\ childDepth' = [childDepth EXCEPT ![c] = depth]
  /\ childGrants' = [childGrants EXCEPT ![c] = grants]
  /\ childEpoch' = [childEpoch EXCEPT ![c] = parentEpoch[p]]
  /\ childResult' = [childResult EXCEPT ![c] = 0]
  /\ collectedResult' = [collectedResult EXCEPT ![c] = 0]
  /\ UNCHANGED <<parentActive, parentEpoch, parentGrants>>

FinishChild(c, terminalState) ==
  /\ childState[c] = "active"
  /\ terminalState \in {"done", "err", "timeout"}
  /\ childState' = [childState EXCEPT ![c] = terminalState]
  /\ childResult' = [childResult EXCEPT ![c] = 1]
  /\ UNCHANGED <<parentActive, parentEpoch, parentGrants, childParent, childDepth, childGrants, childEpoch, collectedResult>>

CollectChild(c) ==
  /\ childState[c] \in TerminalStates
  /\ childResult[c] # 0
  /\ IF collectedResult[c] = 0 THEN
       /\ collectedResult' = [collectedResult EXCEPT ![c] = childResult[c]]
       /\ UNCHANGED <<parentActive, parentEpoch, parentGrants, childState, childParent, childDepth, childGrants, childEpoch, childResult>>
     ELSE IF ALLOW_NON_IDEMPOTENT_COLLECT THEN
       /\ collectedResult' = [collectedResult EXCEPT ![c] = IF collectedResult[c] = 1 THEN 2 ELSE 1]
       /\ UNCHANGED <<parentActive, parentEpoch, parentGrants, childState, childParent, childDepth, childGrants, childEpoch, childResult>>
     ELSE
       /\ UNCHANGED vars

CancelChild(c) ==
  /\ childState[c] = "active"
  /\ childState' = [childState EXCEPT ![c] = "stopped"]
  /\ childResult' = [childResult EXCEPT ![c] = 1]
  /\ UNCHANGED <<parentActive, parentEpoch, parentGrants, childParent, childDepth, childGrants, childEpoch, collectedResult>>

CancelParent(p) ==
  /\ parentActive[p]
  /\ parentActive' = [parentActive EXCEPT ![p] = FALSE]
  /\ IF ALLOW_ORPHAN_ON_CANCEL THEN
       /\ UNCHANGED <<parentEpoch, parentGrants, childState, childParent, childDepth, childGrants, childEpoch, childResult, collectedResult>>
     ELSE
       /\ childState' = [c \in Children |->
            IF childParent[c] = p /\ childState[c] = "active" THEN "stopped" ELSE childState[c]]
       /\ childResult' = [c \in Children |->
            IF childParent[c] = p /\ childState[c] = "active" THEN 1 ELSE childResult[c]]
       /\ UNCHANGED <<parentEpoch, parentGrants, childParent, childDepth, childGrants, childEpoch, collectedResult>>

RestartParent(p) ==
  /\ parentEpoch[p] < MaxEpoch
  /\ parentActive' = [parentActive EXCEPT ![p] = TRUE]
  /\ parentEpoch' = [parentEpoch EXCEPT ![p] = parentEpoch[p] + 1]
  /\ childState' = [c \in Children |->
       IF childParent[c] = p /\ childState[c] = "active" THEN "stopped" ELSE childState[c]]
  /\ childResult' = [c \in Children |->
       IF childParent[c] = p /\ childState[c] = "active" THEN 1 ELSE childResult[c]]
  /\ UNCHANGED <<parentGrants, childParent, childDepth, childGrants, childEpoch, collectedResult>>

Next ==
  \/ \E p \in Parents, c \in Children, d \in 1..(MaxDepth + 1), g \in SUBSET Caps :
       StartChild(p, c, d, g)
  \/ \E c \in Children, st \in {"done", "err", "timeout"} :
       FinishChild(c, st)
  \/ \E c \in Children : CollectChild(c)
  \/ \E c \in Children : CancelChild(c)
  \/ \E p \in Parents : CancelParent(p)
  \/ \E p \in Parents : RestartParent(p)

Spec == Init /\ [][Next]_vars

InvAuthorityNeverEscalates ==
  \A c \in Children :
    childState[c] # "idle" => childGrants[c] \subseteq parentGrants[childParent[c]]

InvDepthAndConcurrencyBounded ==
  /\ \A c \in Children :
       childState[c] # "idle" => childDepth[c] <= MaxDepth
  /\ \A p \in Parents :
       Cardinality(RunningForParent(p)) <= MaxConcurrency

InvParentCancelStopsChildren ==
  \A p \in Parents :
    ~parentActive[p] => RunningForParent(p) = {}

InvCollectIdempotent ==
  \A c \in Children :
    collectedResult[c] # 0 => collectedResult[c] = childResult[c]

=============================================================================
