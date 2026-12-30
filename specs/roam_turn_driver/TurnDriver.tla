---- MODULE TurnDriver ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Calls,
    MaxEpoch,
    ALLOW_DOUBLE_RESULT,
    ALLOW_POST_CANCEL_WRITE,
    ALLOW_DUPLICATE_EFFECT,
    ALLOW_STALE_EPOCH

VARIABLES
    epoch,
    turnState,
    callState,
    terminalCount,
    effectCount,
    postCancelWrites,
    staleEpochAppends

vars == <<epoch, turnState, callState, terminalCount, effectCount, postCancelWrites, staleEpochAppends>>

TerminalCallStates == {"completed", "cancelled", "ambiguous"}

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ turnState \in {"idle", "streaming", "cancelled", "completed"}
    /\ callState \in [Calls -> {"none", "accepted", "completed", "cancelled", "ambiguous"}]
    /\ terminalCount \in [Calls -> 0..2]
    /\ effectCount \in [Calls -> 0..2]
    /\ postCancelWrites \in 0..1
    /\ staleEpochAppends \in 0..1

Init ==
    /\ epoch = 1
    /\ turnState = "idle"
    /\ callState = [c \in Calls |-> "none"]
    /\ terminalCount = [c \in Calls |-> 0]
    /\ effectCount = [c \in Calls |-> 0]
    /\ postCancelWrites = 0
    /\ staleEpochAppends = 0

StartTurn ==
    /\ turnState = "idle"
    /\ turnState' = "streaming"
    /\ UNCHANGED <<epoch, callState, terminalCount, effectCount, postCancelWrites, staleEpochAppends>>

AcceptCall(c) ==
    /\ turnState = "streaming"
    /\ callState[c] = "none"
    /\ callState' = [callState EXCEPT ![c] = "accepted"]
    /\ effectCount' = [effectCount EXCEPT ![c] = 1]
    /\ UNCHANGED <<epoch, turnState, terminalCount, postCancelWrites, staleEpochAppends>>

CompleteCall(c) ==
    /\ turnState = "streaming"
    /\ callState[c] = "accepted"
    /\ callState' = [callState EXCEPT ![c] = "completed"]
    /\ terminalCount' = [terminalCount EXCEPT ![c] = @ + 1]
    /\ UNCHANGED <<epoch, turnState, effectCount, postCancelWrites, staleEpochAppends>>

DoubleResultBug(c) ==
    /\ ALLOW_DOUBLE_RESULT
    /\ callState[c] = "completed"
    /\ terminalCount[c] = 1
    /\ terminalCount' = [terminalCount EXCEPT ![c] = 2]
    /\ UNCHANGED <<epoch, turnState, callState, effectCount, postCancelWrites, staleEpochAppends>>

CancelTurn ==
    /\ turnState = "streaming"
    /\ turnState' = "cancelled"
    /\ callState' = [c \in Calls |->
            IF callState[c] = "accepted" THEN "ambiguous" ELSE callState[c]]
    /\ terminalCount' = [c \in Calls |->
            IF callState[c] = "accepted" THEN terminalCount[c] + 1 ELSE terminalCount[c]]
    /\ UNCHANGED <<epoch, effectCount, postCancelWrites, staleEpochAppends>>

PostCancelWriteBug ==
    /\ ALLOW_POST_CANCEL_WRITE
    /\ turnState = "cancelled"
    /\ postCancelWrites = 0
    /\ postCancelWrites' = 1
    /\ UNCHANGED <<epoch, turnState, callState, terminalCount, effectCount, staleEpochAppends>>

RestartWorker ==
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ turnState' = IF turnState = "streaming" THEN "idle" ELSE turnState
    /\ callState' = [c \in Calls |->
            IF callState[c] = "accepted" THEN "ambiguous" ELSE callState[c]]
    /\ terminalCount' = [c \in Calls |->
            IF callState[c] = "accepted" THEN terminalCount[c] + 1 ELSE terminalCount[c]]
    /\ UNCHANGED <<effectCount, postCancelWrites, staleEpochAppends>>

ReplayDuplicateEffectBug(c) ==
    /\ ALLOW_DUPLICATE_EFFECT
    /\ callState[c] \in TerminalCallStates
    /\ effectCount[c] = 1
    /\ effectCount' = [effectCount EXCEPT ![c] = 2]
    /\ UNCHANGED <<epoch, turnState, callState, terminalCount, postCancelWrites, staleEpochAppends>>

StaleEpochAppendBug ==
    /\ ALLOW_STALE_EPOCH
    /\ epoch > 1
    /\ staleEpochAppends = 0
    /\ staleEpochAppends' = 1
    /\ UNCHANGED <<epoch, turnState, callState, terminalCount, effectCount, postCancelWrites>>

CompleteTurn ==
    /\ turnState = "streaming"
    /\ \A c \in Calls : callState[c] # "accepted"
    /\ turnState' = "completed"
    /\ UNCHANGED <<epoch, callState, terminalCount, effectCount, postCancelWrites, staleEpochAppends>>

Next ==
    \/ StartTurn
    \/ \E c \in Calls : AcceptCall(c)
    \/ \E c \in Calls : CompleteCall(c)
    \/ \E c \in Calls : DoubleResultBug(c)
    \/ CancelTurn
    \/ PostCancelWriteBug
    \/ RestartWorker
    \/ \E c \in Calls : ReplayDuplicateEffectBug(c)
    \/ StaleEpochAppendBug
    \/ CompleteTurn

Spec == Init /\ [][Next]_vars

InvOneTerminalResultPerCall ==
    \A c \in Calls :
        /\ (callState[c] \in TerminalCallStates => terminalCount[c] = 1)
        /\ (callState[c] \in {"none", "accepted"} => terminalCount[c] = 0)

InvNoPostCancelWrite ==
    postCancelWrites = 0

InvNoDuplicateExternalEffect ==
    \A c \in Calls : effectCount[c] <= 1

InvEpochFencedAppend ==
    staleEpochAppends = 0

====
