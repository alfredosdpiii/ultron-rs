---- MODULE Transcript ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    MaxSeq,
    MaxQueue,
    BugDuplicateOnReconnect,
    BugScrollAnchorJump,
    BugDebugLeak,
    BugQueueReorder

VARIABLES
    serverSeq,
    deliveredSeqs,
    duplicateCount,
    pinnedToBottom,
    anchorEntry,
    visibleEntry,
    role,
    debugVisible,
    debugRedacted,
    queueEnqueued,
    queueDequeued,
    disconnected

vars == <<
    serverSeq, deliveredSeqs, duplicateCount,
    pinnedToBottom, anchorEntry, visibleEntry,
    role, debugVisible, debugRedacted,
    queueEnqueued, queueDequeued, disconnected
>>

Roles == {"owner", "viewer"}

Init ==
    /\ serverSeq = 0
    /\ deliveredSeqs = <<>>
    /\ duplicateCount = 0
    /\ pinnedToBottom = TRUE
    /\ anchorEntry = 0
    /\ visibleEntry = 0
    /\ role = "owner"
    /\ debugVisible = TRUE
    /\ debugRedacted = FALSE
    /\ queueEnqueued = <<>>
    /\ queueDequeued = <<>>
    /\ disconnected = FALSE

EmitPart ==
    /\ serverSeq < MaxSeq
    /\ LET nextSeq == serverSeq + 1
       IN /\ serverSeq' = nextSeq
          /\ IF ~disconnected
             THEN /\ deliveredSeqs' = Append(deliveredSeqs, nextSeq)
                  /\ IF pinnedToBottom
                     THEN /\ visibleEntry' = nextSeq
                          /\ anchorEntry' = nextSeq
                     ELSE IF BugScrollAnchorJump
                          THEN /\ visibleEntry' = nextSeq
                               /\ anchorEntry' = anchorEntry
                          ELSE /\ visibleEntry' = anchorEntry
                               /\ anchorEntry' = anchorEntry
             ELSE /\ UNCHANGED <<deliveredSeqs, visibleEntry, anchorEntry>>
    /\ UNCHANGED <<duplicateCount, pinnedToBottom, role, debugVisible, debugRedacted, queueEnqueued, queueDequeued, disconnected>>

ScrollUp ==
    /\ pinnedToBottom = TRUE
    /\ serverSeq > 0
    /\ pinnedToBottom' = FALSE
    /\ anchorEntry' = 1
    /\ visibleEntry' = 1
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, role, debugVisible, debugRedacted, queueEnqueued, queueDequeued, disconnected>>

ScrollToBottom ==
    /\ pinnedToBottom = FALSE
    /\ pinnedToBottom' = TRUE
    /\ anchorEntry' = serverSeq
    /\ visibleEntry' = serverSeq
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, role, debugVisible, debugRedacted, queueEnqueued, queueDequeued, disconnected>>

Disconnect ==
    /\ disconnected = FALSE
    /\ disconnected' = TRUE
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, pinnedToBottom, anchorEntry, visibleEntry, role, debugVisible, debugRedacted, queueEnqueued, queueDequeued>>

Reconnect ==
    /\ disconnected = TRUE
    /\ disconnected' = FALSE
    /\ LET lastDelivered == IF Len(deliveredSeqs) = 0 THEN 0 ELSE deliveredSeqs[Len(deliveredSeqs)]
       IN IF BugDuplicateOnReconnect /\ lastDelivered > 0 /\ duplicateCount = 0
          THEN /\ deliveredSeqs' = Append(deliveredSeqs, lastDelivered)
               /\ duplicateCount' = duplicateCount + 1
          ELSE IF lastDelivered < serverSeq
               THEN /\ deliveredSeqs' = Append(deliveredSeqs, lastDelivered + 1)
                    /\ duplicateCount' = duplicateCount
               ELSE /\ UNCHANGED <<deliveredSeqs, duplicateCount>>
    /\ UNCHANGED <<serverSeq, pinnedToBottom, anchorEntry, visibleEntry, role, debugVisible, debugRedacted, queueEnqueued, queueDequeued>>

SwitchRole(r) ==
    /\ r \in Roles
    /\ r # role
    /\ role' = r
    /\ IF r = "owner"
       THEN /\ debugVisible' = TRUE
            /\ debugRedacted' = FALSE
       ELSE IF BugDebugLeak
            THEN /\ debugVisible' = TRUE
                 /\ debugRedacted' = FALSE
            ELSE /\ debugVisible' = FALSE
                 /\ debugRedacted' = TRUE
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, pinnedToBottom, anchorEntry, visibleEntry, queueEnqueued, queueDequeued, disconnected>>

EnqueuePrompt ==
    /\ Len(queueEnqueued) < MaxQueue
    /\ LET id == Len(queueEnqueued) + 1
       IN queueEnqueued' = Append(queueEnqueued, id)
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, pinnedToBottom, anchorEntry, visibleEntry, role, debugVisible, debugRedacted, queueDequeued, disconnected>>

DequeuePrompt ==
    /\ Len(queueDequeued) < Len(queueEnqueued)
    /\ LET idx == Len(queueDequeued) + 1
           remaining == Len(queueEnqueued) - Len(queueDequeued)
       IN IF BugQueueReorder /\ remaining >= 2
          THEN queueDequeued' = Append(queueDequeued, queueEnqueued[Len(queueEnqueued)])
          ELSE queueDequeued' = Append(queueDequeued, queueEnqueued[idx])
    /\ UNCHANGED <<serverSeq, deliveredSeqs, duplicateCount, pinnedToBottom, anchorEntry, visibleEntry, role, debugVisible, debugRedacted, queueEnqueued, disconnected>>

Next ==
    \/ EmitPart
    \/ ScrollUp
    \/ ScrollToBottom
    \/ Disconnect
    \/ Reconnect
    \/ \E r \in Roles : SwitchRole(r)
    \/ EnqueuePrompt
    \/ DequeuePrompt

Spec == Init /\ [][Next]_vars

InvNoDuplicateOnReconnect ==
    /\ duplicateCount = 0
    /\ \A i, j \in 1..Len(deliveredSeqs) : i < j => deliveredSeqs[i] < deliveredSeqs[j]

InvScrollAnchorPreserved ==
    (~pinnedToBottom) => (visibleEntry = anchorEntry)

InvDebugRedactedForUnauthorized ==
    (role = "viewer") => (~debugVisible /\ debugRedacted)

InvQueueOrderPreserved ==
    \A i \in 1..Len(queueDequeued) : queueDequeued[i] = queueEnqueued[i]

====
