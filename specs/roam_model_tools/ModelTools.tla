--------------------------- MODULE ModelTools ---------------------------
EXTENDS Naturals

CONSTANTS
  Calls,
  ALLOW_CAPABILITY_MISMATCH,
  ALLOW_REINVOKE_DURABLE,
  ALLOW_BOUNDS_BYPASS,
  ALLOW_DUPLICATE_DISPATCH

VARIABLES
  modelEnabled,
  callStatus,
  callReqCap,
  callModelCap,
  callConsent,
  callBoundsOk,
  callDispatches,
  callDurable,
  callReopenedAfterDisable,
  callReinvokedDurable,
  callCancelCount

vars == <<modelEnabled, callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

\* Capabilities: 0 = image_gen, 1 = classify
Caps == 0..1
\* Lifecycle: 0 = idle, 1 = running, 2 = completed, 3 = failed, 4 = cancelled
Statuses == 0..4

TypeOK ==
  /\ modelEnabled \in BOOLEAN
  /\ callStatus \in [Calls -> Statuses]
  /\ callReqCap \in [Calls -> Caps]
  /\ callModelCap \in [Calls -> Caps]
  /\ callConsent \in [Calls -> BOOLEAN]
  /\ callBoundsOk \in [Calls -> BOOLEAN]
  /\ callDispatches \in [Calls -> 0..3]
  /\ callDurable \in [Calls -> BOOLEAN]
  /\ callReopenedAfterDisable \in [Calls -> BOOLEAN]
  /\ callReinvokedDurable \in [Calls -> BOOLEAN]
  /\ callCancelCount \in [Calls -> 0..2]

Init ==
  /\ modelEnabled = TRUE
  /\ callStatus = [c \in Calls |-> 0]
  /\ callReqCap = [c \in Calls |-> 0]
  /\ callModelCap = [c \in Calls |-> 0]
  /\ callConsent = [c \in Calls |-> FALSE]
  /\ callBoundsOk = [c \in Calls |-> TRUE]
  /\ callDispatches = [c \in Calls |-> 0]
  /\ callDurable = [c \in Calls |-> FALSE]
  /\ callReopenedAfterDisable = [c \in Calls |-> FALSE]
  /\ callReinvokedDurable = [c \in Calls |-> FALSE]
  /\ callCancelCount = [c \in Calls |-> 0]

DisableModel ==
  /\ modelEnabled
  /\ modelEnabled' = FALSE
  /\ UNCHANGED <<callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

EnableModel ==
  /\ ~modelEnabled
  /\ modelEnabled' = TRUE
  /\ UNCHANGED <<callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

DispatchValid(c, cap) ==
  /\ modelEnabled
  /\ callStatus[c] = 0
  /\ callDispatches[c] = 0
  /\ callStatus' = [callStatus EXCEPT ![c] = 1]
  /\ callReqCap' = [callReqCap EXCEPT ![c] = cap]
  /\ callModelCap' = [callModelCap EXCEPT ![c] = cap]
  /\ callConsent' = [callConsent EXCEPT ![c] = TRUE]
  /\ callBoundsOk' = [callBoundsOk EXCEPT ![c] = TRUE]
  /\ callDispatches' = [callDispatches EXCEPT ![c] = 1]
  /\ UNCHANGED <<modelEnabled, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

DispatchBugCapabilityMismatch(c, cap) ==
  /\ ALLOW_CAPABILITY_MISMATCH
  /\ modelEnabled
  /\ callStatus[c] = 0
  /\ callDispatches[c] = 0
  /\ callStatus' = [callStatus EXCEPT ![c] = 1]
  /\ callReqCap' = [callReqCap EXCEPT ![c] = cap]
  /\ callModelCap' = [callModelCap EXCEPT ![c] = 1 - cap]
  /\ callConsent' = [callConsent EXCEPT ![c] = TRUE]
  /\ callBoundsOk' = [callBoundsOk EXCEPT ![c] = TRUE]
  /\ callDispatches' = [callDispatches EXCEPT ![c] = 1]
  /\ UNCHANGED <<modelEnabled, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

CompleteValid(c) ==
  /\ callStatus[c] = 1
  /\ callStatus' = [callStatus EXCEPT ![c] = 2]
  /\ callDurable' = [callDurable EXCEPT ![c] = TRUE]
  /\ callBoundsOk' = [callBoundsOk EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<modelEnabled, callReqCap, callModelCap, callConsent, callDispatches, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

CompleteBugBoundsBypass(c) ==
  /\ ALLOW_BOUNDS_BYPASS
  /\ callStatus[c] = 1
  /\ callStatus' = [callStatus EXCEPT ![c] = 2]
  /\ callDurable' = [callDurable EXCEPT ![c] = TRUE]
  /\ callBoundsOk' = [callBoundsOk EXCEPT ![c] = FALSE]
  /\ UNCHANGED <<modelEnabled, callReqCap, callModelCap, callConsent, callDispatches, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

ReopenDurable(c) ==
  /\ callStatus[c] = 2
  /\ callDurable[c]
  /\ ~callReopenedAfterDisable[c]
  /\ ~modelEnabled
  /\ callReopenedAfterDisable' = [callReopenedAfterDisable EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<modelEnabled, callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReinvokedDurable, callCancelCount>>

ReopenBugReinvokeDurable(c) ==
  /\ ALLOW_REINVOKE_DURABLE
  /\ callStatus[c] = 2
  /\ callDurable[c]
  /\ ~callReinvokedDurable[c]
  /\ callReinvokedDurable' = [callReinvokedDurable EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<modelEnabled, callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callCancelCount>>

CancelRunning(c) ==
  /\ callStatus[c] = 1
  /\ callCancelCount[c] < 2
  /\ callStatus' = [callStatus EXCEPT ![c] = 4]
  /\ callCancelCount' = [callCancelCount EXCEPT ![c] = callCancelCount[c] + 1]
  /\ UNCHANGED <<modelEnabled, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callReinvokedDurable>>

CancelIdempotentAgain(c) ==
  /\ callStatus[c] = 4
  /\ callCancelCount[c] < 2
  /\ callCancelCount' = [callCancelCount EXCEPT ![c] = callCancelCount[c] + 1]
  /\ UNCHANGED <<modelEnabled, callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDispatches, callDurable, callReopenedAfterDisable, callReinvokedDurable>>

DispatchBugDuplicate(c) ==
  /\ ALLOW_DUPLICATE_DISPATCH
  /\ callStatus[c] \in {1, 4}
  /\ callDispatches[c] < 2
  /\ callDispatches' = [callDispatches EXCEPT ![c] = callDispatches[c] + 1]
  /\ UNCHANGED <<modelEnabled, callStatus, callReqCap, callModelCap, callConsent, callBoundsOk, callDurable, callReopenedAfterDisable, callReinvokedDurable, callCancelCount>>

Next ==
  \/ DisableModel
  \/ EnableModel
  \/ \E c \in Calls : \E cap \in Caps : DispatchValid(c, cap)
  \/ \E c \in Calls : \E cap \in Caps : DispatchBugCapabilityMismatch(c, cap)
  \/ \E c \in Calls : CompleteValid(c)
  \/ \E c \in Calls : CompleteBugBoundsBypass(c)
  \/ \E c \in Calls : ReopenDurable(c)
  \/ \E c \in Calls : ReopenBugReinvokeDurable(c)
  \/ \E c \in Calls : CancelRunning(c)
  \/ \E c \in Calls : CancelIdempotentAgain(c)
  \/ \E c \in Calls : DispatchBugDuplicate(c)

Spec == Init /\ [][Next]_vars

InvCapabilityMatched ==
  \A c \in Calls : callDispatches[c] > 0 => callReqCap[c] = callModelCap[c]

InvDurableResultNoReinvoke ==
  \A c \in Calls : ~callReinvokedDurable[c]

InvBoundsEnforced ==
  \A c \in Calls : callStatus[c] = 2 => (callConsent[c] /\ callBoundsOk[c])

InvCancelIdempotent ==
  \A c \in Calls :
    /\ callDispatches[c] <= 1
    /\ (callCancelCount[c] > 0 => callStatus[c] = 4)

=============================================================================
