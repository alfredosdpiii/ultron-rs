---- MODULE Layout ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    NodeIds,
    MinRatioBp,
    MaxRatioBp,
    MaxStack,
    AllowTreeCycle,
    AllowBadRatio,
    AllowInvalidFocus,
    AllowBadPhoneBack

VARIABLES
    kind,
    parent,
    ratioBp,
    focused,
    phoneStack,
    phoneBackTarget,
    phoneBackExpected

vars == <<kind, parent, ratioBp, focused, phoneStack, phoneBackTarget, phoneBackExpected>>

None == 0
ActiveNodes == {n \in NodeIds : kind[n] # "none"}
ActiveLeaves == {n \in NodeIds : kind[n] = "leaf"}
ActiveSplits == {n \in NodeIds : kind[n] = "split"}
FreeNodes == {n \in NodeIds : kind[n] = "none"}

TypeOK ==
    /\ kind \in [NodeIds -> {"none", "leaf", "split"}]
    /\ parent \in [NodeIds -> NodeIds \cup {None}]
    /\ ratioBp \in [NodeIds -> 0..10000]
    /\ focused \in NodeIds \cup {None}
    /\ phoneStack \in Seq(NodeIds)
    /\ Len(phoneStack) <= MaxStack
    /\ phoneBackTarget \in NodeIds \cup {None}
    /\ phoneBackExpected \in NodeIds \cup {None}

Init ==
    /\ kind = [n \in NodeIds |-> IF n = 1 THEN "leaf" ELSE "none"]
    /\ parent = [n \in NodeIds |-> None]
    /\ ratioBp = [n \in NodeIds |-> 0]
    /\ focused = 1
    /\ phoneStack = <<1>>
    /\ phoneBackTarget = None
    /\ phoneBackExpected = None

RECURSIVE Reaches(_, _, _)
Reaches(cur, target, steps) ==
    IF steps = 0 \/ cur = None THEN FALSE
    ELSE IF parent[cur] = target THEN TRUE
    ELSE Reaches(parent[cur], target, steps - 1)

MinOf(S) == CHOOSE x \in S : \A y \in S : x <= y

SplitLeaf(leaf, splitId, newLeafId) ==
    /\ leaf \in ActiveLeaves
    /\ Cardinality(FreeNodes) >= 2
    /\ splitId = MinOf(FreeNodes)
    /\ newLeafId = MinOf(FreeNodes \ {splitId})
    /\ kind' = [kind EXCEPT ![splitId] = "split", ![newLeafId] = "leaf"]
    /\ parent' = [parent EXCEPT
            ![splitId] = parent[leaf],
            ![leaf] = splitId,
            ![newLeafId] = splitId]
    /\ ratioBp' = [ratioBp EXCEPT ![splitId] = 5000]
    /\ focused' = newLeafId
    /\ phoneStack' = IF Len(phoneStack) < MaxStack THEN Append(phoneStack, newLeafId) ELSE phoneStack
    /\ phoneBackTarget' = None
    /\ phoneBackExpected' = None

ResizeSplitValid(s, r) ==
    /\ s \in ActiveSplits
    /\ r \in {MinRatioBp, 5000, MaxRatioBp}
    /\ ratioBp' = [ratioBp EXCEPT ![s] = r]
    /\ UNCHANGED <<kind, parent, focused, phoneStack, phoneBackTarget, phoneBackExpected>>

ResizeSplitBroken(s) ==
    /\ AllowBadRatio
    /\ s \in ActiveSplits
    /\ ratioBp' = [ratioBp EXCEPT ![s] = MinRatioBp - 500]
    /\ UNCHANGED <<kind, parent, focused, phoneStack, phoneBackTarget, phoneBackExpected>>

FocusLeaf(leaf) ==
    /\ leaf \in ActiveLeaves
    /\ leaf # focused
    /\ focused' = leaf
    /\ phoneStack' = IF Len(phoneStack) < MaxStack THEN Append(phoneStack, leaf) ELSE phoneStack
    /\ phoneBackTarget' = None
    /\ phoneBackExpected' = None
    /\ UNCHANGED <<kind, parent, ratioBp>>

CloseLeaf(leaf) ==
    /\ leaf \in ActiveLeaves
    /\ Cardinality(ActiveLeaves) > 1
    /\ parent[leaf] \in ActiveSplits
    /\ LET s == parent[leaf]
           siblings == {n \in ActiveNodes : parent[n] = s /\ n # leaf}
       IN /\ Cardinality(siblings) = 1
          /\ LET sib == CHOOSE n \in siblings : TRUE
                 remainingLeaves == ActiveLeaves \ {leaf}
                 nextFocus == IF focused = leaf THEN (CHOOSE l \in remainingLeaves : TRUE) ELSE focused
             IN /\ kind' = [kind EXCEPT ![leaf] = "none", ![s] = "none"]
                /\ parent' = [parent EXCEPT ![leaf] = None, ![s] = None, ![sib] = parent[s]]
                /\ ratioBp' = [ratioBp EXCEPT ![s] = 0]
                /\ focused' = IF AllowInvalidFocus THEN leaf ELSE nextFocus
                /\ phoneStack' = <<nextFocus>>
                /\ phoneBackTarget' = None
                /\ phoneBackExpected' = None

PhoneBack ==
    /\ Len(phoneStack) >= 2
    /\ LET prev == phoneStack[Len(phoneStack) - 1]
       IN /\ prev \in ActiveLeaves
          /\ phoneStack' = SubSeq(phoneStack, 1, Len(phoneStack) - 1)
          /\ IF AllowBadPhoneBack
             THEN /\ LET wrong == CHOOSE l \in ActiveLeaves : l # prev
                      IN /\ focused' = wrong
                         /\ phoneBackTarget' = wrong
                         /\ phoneBackExpected' = prev
             ELSE /\ focused' = prev
                  /\ phoneBackTarget' = prev
                  /\ phoneBackExpected' = prev
          /\ UNCHANGED <<kind, parent, ratioBp>>

CreateCycleBroken(s, child) ==
    /\ AllowTreeCycle
    /\ \A n \in ActiveNodes : ~Reaches(n, n, Cardinality(NodeIds))
    /\ s \in ActiveSplits
    /\ child \in ActiveNodes
    /\ parent[child] = s
    /\ parent' = [parent EXCEPT ![s] = child]
    /\ UNCHANGED <<kind, ratioBp, focused, phoneStack, phoneBackTarget, phoneBackExpected>>

Next ==
    \/ \E l \in ActiveLeaves, s \in FreeNodes, nl \in FreeNodes : SplitLeaf(l, s, nl)
    \/ \E s \in ActiveSplits, r \in {MinRatioBp, 5000, MaxRatioBp} : ResizeSplitValid(s, r)
    \/ \E s \in ActiveSplits : ResizeSplitBroken(s)
    \/ \E l \in ActiveLeaves : FocusLeaf(l)
    \/ \E l \in ActiveLeaves : CloseLeaf(l)
    \/ PhoneBack
    \/ \E s \in ActiveSplits, c \in ActiveNodes : CreateCycleBroken(s, c)

Spec == Init /\ [][Next]_vars

InvTreeAcyclic ==
    \A n \in ActiveNodes : ~Reaches(n, n, Cardinality(NodeIds))

InvMinRatioBounded ==
    \A s \in ActiveSplits : ratioBp[s] >= MinRatioBp /\ ratioBp[s] <= MaxRatioBp

InvActiveFocusValid ==
    ActiveLeaves # {} => focused \in ActiveLeaves

InvPhoneBackRestoresPane ==
    phoneBackExpected # None => phoneBackTarget = phoneBackExpected

====
