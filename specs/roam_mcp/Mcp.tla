---- MODULE Mcp ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Servers,
    Tools,
    MAX_CANCEL_STEPS,
    ALLOW_REVOKED_CREDENTIAL_CALL,
    ALLOW_REMOVED_CONFIG_TOOLS,
    ALLOW_DISABLED_TOOL_CALL,
    ALLOW_UNBOUNDED_CANCEL

VARIABLES
    configured,
    credState,
    disabledTools,
    exposedTools,
    childState,
    inFlight,
    cancelSteps,
    lastCallServer,
    lastCallTool,
    lastCallSucceeded,
    lastCallCredState,
    lastCallWasDisabled

vars == <<
    configured,
    credState,
    disabledTools,
    exposedTools,
    childState,
    inFlight,
    cancelSteps,
    lastCallServer,
    lastCallTool,
    lastCallSucceeded,
    lastCallCredState,
    lastCallWasDisabled
>>

CredStates == {"active", "expired", "revoked"}
ChildStates == {"stopped", "running", "stopping"}

TypeOK ==
    /\ configured \subseteq Servers
    /\ credState \in [Servers -> CredStates]
    /\ disabledTools \subseteq (Servers \X Tools)
    /\ exposedTools \subseteq (Servers \X Tools)
    /\ childState \in [Servers -> ChildStates]
    /\ inFlight \subseteq (Servers \X Tools)
    /\ cancelSteps \in [Servers -> 0..(MAX_CANCEL_STEPS + 1)]
    /\ lastCallServer \in Servers
    /\ lastCallTool \in Tools
    /\ lastCallSucceeded \in BOOLEAN
    /\ lastCallCredState \in CredStates
    /\ lastCallWasDisabled \in BOOLEAN

Init ==
    /\ configured = Servers
    /\ credState = [s \in Servers |-> "active"]
    /\ disabledTools = {}
    /\ exposedTools = {<<s, t>> : s \in Servers, t \in Tools}
    /\ childState = [s \in Servers |-> "running"]
    /\ inFlight = {}
    /\ cancelSteps = [s \in Servers |-> 0]
    /\ lastCallServer = CHOOSE s \in Servers : TRUE
    /\ lastCallTool = CHOOSE t \in Tools : TRUE
    /\ lastCallSucceeded = FALSE
    /\ lastCallCredState = "active"
    /\ lastCallWasDisabled = FALSE

DisableTool(s, t) ==
    /\ s \in configured
    /\ <<s, t>> \notin disabledTools
    /\ disabledTools' = disabledTools \cup {<<s, t>>}
    /\ exposedTools' = exposedTools \ {<<s, t>>}
    /\ UNCHANGED <<configured, credState, childState, inFlight, cancelSteps,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

EnableTool(s, t) ==
    /\ s \in configured
    /\ <<s, t>> \in disabledTools
    /\ disabledTools' = disabledTools \ {<<s, t>>}
    /\ exposedTools' =
        IF credState[s] = "active" THEN exposedTools \cup {<<s, t>>} ELSE exposedTools
    /\ UNCHANGED <<configured, credState, childState, inFlight, cancelSteps,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

RevokeOrExpireCredential(s, nextState) ==
    /\ s \in configured
    /\ nextState \in {"expired", "revoked"}
    /\ credState[s] = "active"
    /\ credState' = [credState EXCEPT ![s] = nextState]
    /\ exposedTools' = {p \in exposedTools : p[1] # s}
    /\ inFlight' = {p \in inFlight : p[1] # s}
    /\ UNCHANGED <<configured, disabledTools, childState, cancelSteps,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

RemoveConfig(s) ==
    /\ s \in configured
    /\ configured' = configured \ {s}
    /\ exposedTools' =
        IF ALLOW_REMOVED_CONFIG_TOOLS
        THEN exposedTools
        ELSE {p \in exposedTools : p[1] # s}
    /\ childState' = [childState EXCEPT ![s] = IF @ = "running" THEN "stopping" ELSE @]
    /\ inFlight' = {p \in inFlight : p[1] # s}
    /\ UNCHANGED <<credState, disabledTools, cancelSteps,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

StartCall(s, t) ==
    /\ s \in configured
    /\ childState[s] = "running"
    /\ <<s, t>> \notin inFlight
    /\ \/ (credState[s] = "active" /\ <<s, t>> \notin disabledTools)
       \/ (ALLOW_REVOKED_CREDENTIAL_CALL /\ credState[s] # "active" /\ <<s, t>> \notin disabledTools)
       \/ (ALLOW_DISABLED_TOOL_CALL /\ credState[s] = "active" /\ <<s, t>> \in disabledTools)
    /\ inFlight' = inFlight \cup {<<s, t>>}
    /\ lastCallServer' = s
    /\ lastCallTool' = t
    /\ lastCallSucceeded' = TRUE
    /\ lastCallCredState' = credState[s]
    /\ lastCallWasDisabled' = (<<s, t>> \in disabledTools)
    /\ UNCHANGED <<configured, credState, disabledTools, exposedTools, childState, cancelSteps>>

CompleteCall(s, t) ==
    /\ <<s, t>> \in inFlight
    /\ inFlight' = inFlight \ {<<s, t>>}
    /\ UNCHANGED <<configured, credState, disabledTools, exposedTools, childState, cancelSteps,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

CancelOrShutdownStep(s) ==
    /\ childState[s] = "stopping"
    /\ \/ /\ cancelSteps[s] < MAX_CANCEL_STEPS
          /\ cancelSteps' = [cancelSteps EXCEPT ![s] = @ + 1]
          /\ childState' = [childState EXCEPT ![s] = IF (~ALLOW_UNBOUNDED_CANCEL /\ cancelSteps[s] + 1 = MAX_CANCEL_STEPS) THEN "stopped" ELSE "stopping"]
       \/ /\ ALLOW_UNBOUNDED_CANCEL
          /\ cancelSteps[s] = MAX_CANCEL_STEPS
          /\ cancelSteps' = [cancelSteps EXCEPT ![s] = MAX_CANCEL_STEPS + 1]
          /\ childState' = childState
    /\ UNCHANGED <<configured, credState, disabledTools, exposedTools, inFlight,
                   lastCallServer, lastCallTool, lastCallSucceeded,
                   lastCallCredState, lastCallWasDisabled>>

Next ==
    \/ \E s \in Servers, t \in Tools : DisableTool(s, t)
    \/ \E s \in Servers, t \in Tools : EnableTool(s, t)
    \/ \E s \in Servers, st \in {"expired", "revoked"} : RevokeOrExpireCredential(s, st)
    \/ \E s \in Servers : RemoveConfig(s)
    \/ \E s \in Servers, t \in Tools : StartCall(s, t)
    \/ \E s \in Servers, t \in Tools : CompleteCall(s, t)
    \/ \E s \in Servers : CancelOrShutdownStep(s)

Spec == Init /\ [][Next]_vars

InvRevokedCredentialDenied ==
    lastCallSucceeded => lastCallCredState = "active"

InvRemovedConfigRemovesTools ==
    \A p \in exposedTools : p[1] \in configured

InvDisabledToolNeverCalled ==
    lastCallSucceeded => ~lastCallWasDisabled

InvBoundedCancelShutdown ==
    \A s \in Servers : cancelSteps[s] <= MAX_CANCEL_STEPS

====
