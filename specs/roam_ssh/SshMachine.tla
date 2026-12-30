---------------------------- MODULE SshMachine ----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Hosts,
    Keys,
    ALLOW_UNAPPROVED_CONNECT,
    ALLOW_CHANGED_KEY_CONNECT,
    ALLOW_LOCAL_FALLBACK,
    ALLOW_WORK_RULE_BYPASS

VARIABLES
    state,
    pinnedKey,
    presentedKey,
    reconnectEpoch,
    leaseHasWork,
    localFallbackUsed,
    workRuleBypassed

vars == <<state, pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

States == {"Unapproved", "Bootstrapping", "Connected", "Disconnected", "KeyMismatch"}
KeyOrNone == Keys \cup {"none"}

TypeOK ==
    /\ state \in [Hosts -> States]
    /\ pinnedKey \in [Hosts -> KeyOrNone]
    /\ presentedKey \in [Hosts -> Keys]
    /\ reconnectEpoch \in [Hosts -> 0..3]
    /\ leaseHasWork \in [Hosts -> BOOLEAN]
    /\ localFallbackUsed \in [Hosts -> BOOLEAN]
    /\ workRuleBypassed \in [Hosts -> BOOLEAN]

Init ==
    /\ state = [h \in Hosts |-> "Unapproved"]
    /\ pinnedKey = [h \in Hosts |-> "none"]
    /\ presentedKey \in [Hosts -> Keys]
    /\ reconnectEpoch = [h \in Hosts |-> 0]
    /\ leaseHasWork = [h \in Hosts |-> FALSE]
    /\ localFallbackUsed = [h \in Hosts |-> FALSE]
    /\ workRuleBypassed = [h \in Hosts |-> FALSE]

ApproveHostKey(h) ==
    /\ state[h] \in {"Unapproved", "KeyMismatch", "Disconnected"}
    /\ pinnedKey' = [pinnedKey EXCEPT ![h] = presentedKey[h]]
    /\ state' = [state EXCEPT ![h] = "Disconnected"]
    /\ UNCHANGED <<presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

BeginBootstrap(h) ==
    /\ state[h] \in {"Unapproved", "Disconnected"}
    /\ IF pinnedKey[h] = "none"
       THEN /\ ALLOW_UNAPPROVED_CONNECT
            /\ state' = [state EXCEPT ![h] = "Bootstrapping"]
            /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>
       ELSE IF presentedKey[h] # pinnedKey[h]
            THEN /\ IF ALLOW_CHANGED_KEY_CONNECT
                    THEN state' = [state EXCEPT ![h] = "Bootstrapping"]
                    ELSE state' = [state EXCEPT ![h] = "KeyMismatch"]
                 /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>
            ELSE /\ state' = [state EXCEPT ![h] = "Bootstrapping"]
                 /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

FinishBootstrap(h) ==
    /\ state[h] = "Bootstrapping"
    /\ reconnectEpoch[h] < 3
    /\ IF pinnedKey[h] # "none" /\ presentedKey[h] # pinnedKey[h] /\ ~ALLOW_CHANGED_KEY_CONNECT
       THEN /\ state' = [state EXCEPT ![h] = "KeyMismatch"]
            /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>
       ELSE /\ state' = [state EXCEPT ![h] = "Connected"]
            /\ reconnectEpoch' = [reconnectEpoch EXCEPT ![h] = @ + 1]
            /\ UNCHANGED <<pinnedKey, presentedKey, leaseHasWork, localFallbackUsed, workRuleBypassed>>

AbortBootstrap(h) ==
    /\ state[h] = "Bootstrapping"
    /\ state' = [state EXCEPT ![h] = "Disconnected"]
    /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

RotateRemoteHostKey(h, k) ==
    /\ k \in Keys
    /\ k # presentedKey[h]
    /\ presentedKey' = [presentedKey EXCEPT ![h] = k]
    /\ state' = [state EXCEPT ![h] =
            IF pinnedKey[h] # "none" /\ k # pinnedKey[h] /\ ~ALLOW_CHANGED_KEY_CONNECT
            THEN "KeyMismatch"
            ELSE state[h]]
    /\ UNCHANGED <<pinnedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

DropTransport(h) ==
    /\ state[h] = "Connected"
    /\ state' = [state EXCEPT ![h] = "Disconnected"]
    /\ UNCHANGED <<pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed, workRuleBypassed>>

ToggleWorkGrant(h) ==
    /\ leaseHasWork' = [leaseHasWork EXCEPT ![h] = ~@]
    /\ UNCHANGED <<state, pinnedKey, presentedKey, reconnectEpoch, localFallbackUsed, workRuleBypassed>>

AttemptRemoteOp(h) ==
    IF state[h] \in {"Disconnected", "KeyMismatch"}
    THEN IF ALLOW_LOCAL_FALLBACK
         THEN /\ localFallbackUsed' = [localFallbackUsed EXCEPT ![h] = TRUE]
              /\ UNCHANGED <<state, pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, workRuleBypassed>>
         ELSE UNCHANGED vars
    ELSE IF state[h] = "Connected"
         THEN IF ~leaseHasWork[h] /\ ALLOW_WORK_RULE_BYPASS
              THEN /\ workRuleBypassed' = [workRuleBypassed EXCEPT ![h] = TRUE]
                   /\ UNCHANGED <<state, pinnedKey, presentedKey, reconnectEpoch, leaseHasWork, localFallbackUsed>>
              ELSE UNCHANGED vars
         ELSE UNCHANGED vars

Next ==
    \E h \in Hosts :
        \/ ApproveHostKey(h)
        \/ BeginBootstrap(h)
        \/ FinishBootstrap(h)
        \/ AbortBootstrap(h)
        \/ \E k \in Keys : RotateRemoteHostKey(h, k)
        \/ DropTransport(h)
        \/ ToggleWorkGrant(h)
        \/ AttemptRemoteOp(h)

Spec == Init /\ [][Next]_vars

InvHostKeyApprovedBeforeConnect ==
    \A h \in Hosts :
        state[h] \in {"Bootstrapping", "Connected"} => pinnedKey[h] # "none"

InvChangedHostKeyBlocked ==
    \A h \in Hosts :
        (pinnedKey[h] # "none" /\ presentedKey[h] # pinnedKey[h]) => state[h] # "Connected"

InvDisconnectNeverFallsBackLocal ==
    \A h \in Hosts : ~localFallbackUsed[h]

InvRemoteWorkRulesEnforced ==
    \A h \in Hosts : ~workRuleBypassed[h]
=============================================================================
