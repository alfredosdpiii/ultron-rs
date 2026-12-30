---- MODULE Sources ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Sources,
    Versions,
    Plugins,
    BUG_DROP_LAST_VALID,
    BUG_PREVIEW_MUTATES,
    BUG_BYPASS_POLICY,
    BUG_ALLOW_CYCLE_OR_DUP

ASSUME BUG_DROP_LAST_VALID \in BOOLEAN
ASSUME BUG_PREVIEW_MUTATES \in BOOLEAN
ASSUME BUG_BYPASS_POLICY \in BOOLEAN
ASSUME BUG_ALLOW_CYCLE_OR_DUP \in BOOLEAN

None == "none"

VARIABLES
    state,
    activeCopy,
    lastValid,
    hadValid,
    policyAdmitted,
    previewMutated,
    activePlugins,
    depCycleActive,
    dupActive

vars == <<state, activeCopy, lastValid, hadValid, policyAdmitted,
          previewMutated, activePlugins, depCycleActive, dupActive>>

Init ==
    /\ state = [s \in Sources |-> "empty"]
    /\ activeCopy = [s \in Sources |-> None]
    /\ lastValid = [s \in Sources |-> None]
    /\ hadValid = [s \in Sources |-> FALSE]
    /\ policyAdmitted \in SUBSET Sources
    /\ previewMutated = FALSE
    /\ activePlugins = {}
    /\ depCycleActive = FALSE
    /\ dupActive = FALSE

Preview(s, v) ==
    /\ s \in Sources
    /\ v \in Versions
    /\ IF BUG_PREVIEW_MUTATES
       THEN /\ previewMutated' = TRUE
            /\ activeCopy' = [activeCopy EXCEPT ![s] = v]
            /\ UNCHANGED <<state, lastValid, hadValid, policyAdmitted,
                           activePlugins, depCycleActive, dupActive>>
       ELSE /\ UNCHANGED vars

InstallSuccess(s, v, p) ==
    /\ s \in Sources
    /\ v \in Versions
    /\ p \in Plugins
    /\ (BUG_BYPASS_POLICY \/ s \in policyAdmitted)
    /\ state' = [state EXCEPT ![s] = "active"]
    /\ activeCopy' = [activeCopy EXCEPT ![s] = v]
    /\ lastValid' = [lastValid EXCEPT ![s] = v]
    /\ hadValid' = [hadValid EXCEPT ![s] = TRUE]
    /\ IF p \in activePlugins
       THEN /\ IF BUG_ALLOW_CYCLE_OR_DUP
               THEN /\ dupActive' = TRUE
                    /\ activePlugins' = activePlugins \union {p}
               ELSE /\ dupActive' = dupActive
                    /\ activePlugins' = activePlugins
       ELSE /\ dupActive' = dupActive
            /\ activePlugins' = activePlugins \union {p}
    /\ UNCHANGED <<policyAdmitted, previewMutated, depCycleActive>>

UpdateOrRetryFail(s) ==
    /\ s \in Sources
    /\ state[s] \in {"active", "failed"}
    /\ state' = [state EXCEPT ![s] = "failed"]
    /\ IF BUG_DROP_LAST_VALID /\ hadValid[s]
       THEN /\ lastValid' = [lastValid EXCEPT ![s] = None]
            /\ activeCopy' = [activeCopy EXCEPT ![s] = None]
       ELSE /\ lastValid' = lastValid
            /\ activeCopy' = activeCopy
    /\ UNCHANGED <<hadValid, policyAdmitted, previewMutated, activePlugins, depCycleActive, dupActive>>

RemoveSource(s) ==
    /\ s \in Sources
    /\ state[s] # "empty"
    /\ state' = [state EXCEPT ![s] = "removed"]
    /\ activeCopy' = [activeCopy EXCEPT ![s] = None]
    /\ lastValid' = [lastValid EXCEPT ![s] = None]
    /\ hadValid' = [hadValid EXCEPT ![s] = FALSE]
    /\ UNCHANGED <<policyAdmitted, previewMutated, activePlugins, depCycleActive, dupActive>>

ActivateCycle ==
    /\ BUG_ALLOW_CYCLE_OR_DUP
    /\ depCycleActive' = TRUE
    /\ UNCHANGED <<state, activeCopy, lastValid, hadValid, policyAdmitted,
                   previewMutated, activePlugins, dupActive>>

Next ==
    \/ \E s \in Sources, v \in Versions : Preview(s, v)
    \/ \E s \in Sources, v \in Versions, p \in Plugins : InstallSuccess(s, v, p)
    \/ \E s \in Sources : UpdateOrRetryFail(s)
    \/ \E s \in Sources : RemoveSource(s)
    \/ ActivateCycle

Spec == Init /\ [][Next]_vars

InvLastValidPreserved ==
    \A s \in Sources :
        (state[s] # "removed" /\ hadValid[s]) => lastValid[s] # None

InvPreviewPure ==
    ~previewMutated

InvPolicyAdmittedOnly ==
    \A s \in Sources :
        (state[s] = "active") => s \in policyAdmitted

InvNoCycleOrDuplicateActive ==
    (~depCycleActive) /\ (~dupActive)

====
