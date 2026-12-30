---- MODULE RadiusServices ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    ALLOW_IDENTITY_DRIFT_OR_FALLBACK,
    BYPASS_QUOTA_OR_ALLOC,
    KEEP_SERVICES_ON_EXPIRY,
    SKIP_DISCONNECT_CLEANUP

VARIABLES
    authState,            \* "Active" | "Expired" | "Revoked"
    gatewayConnected,     \* BOOLEAN
    selectedMachine,      \* "None" | "M1" | "M2"
    activeLeases,         \* SUBSET {"M1", "M2"}
    quotaUsed,            \* 0..2
    activeStreams,        \* 0..2
    activeForwards,       \* 0..2
    sessionIdentity,      \* "SessOwner" | "Mutated"
    permissionChecked,    \* BOOLEAN
    fellBackToThisDevice, \* BOOLEAN
    quotaBreached,        \* BOOLEAN
    orphanLeases          \* BOOLEAN

vars == <<authState, gatewayConnected, selectedMachine, activeLeases,
          quotaUsed, activeStreams, activeForwards, sessionIdentity,
          permissionChecked, fellBackToThisDevice, quotaBreached, orphanLeases>>

Machines == {"M1", "M2"}
MaxLeases == 1
MaxQuota == 2
MaxStreams == 2
MaxForwards == 2

Init ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ selectedMachine = "None"
    /\ activeLeases = {}
    /\ quotaUsed = 0
    /\ activeStreams = 0
    /\ activeForwards = 0
    /\ sessionIdentity = "SessOwner"
    /\ permissionChecked = TRUE
    /\ fellBackToThisDevice = FALSE
    /\ quotaBreached = FALSE
    /\ orphanLeases = FALSE

SelectMachine(m) ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ m \in Machines
    /\ selectedMachine' = m
    /\ UNCHANGED <<authState, gatewayConnected, activeLeases, quotaUsed,
                   activeStreams, activeForwards, sessionIdentity,
                   permissionChecked, fellBackToThisDevice, quotaBreached, orphanLeases>>

AllocateLease(m) ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ m \in Machines
    /\ m \notin activeLeases
    /\ IF Cardinality(activeLeases) < MaxLeases
       THEN /\ activeLeases' = activeLeases \cup {m}
            /\ selectedMachine' = m
            /\ UNCHANGED <<quotaBreached>>
       ELSE IF BYPASS_QUOTA_OR_ALLOC
            THEN /\ activeLeases' = activeLeases \cup {m}
                 /\ selectedMachine' = m
                 /\ quotaBreached' = TRUE
            ELSE UNCHANGED <<activeLeases, selectedMachine, quotaBreached>>
    /\ UNCHANGED <<authState, gatewayConnected, quotaUsed, activeStreams,
                   activeForwards, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, orphanLeases>>

DispatchService ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ activeStreams < MaxStreams
    /\ IF selectedMachine \in activeLeases /\ quotaUsed < MaxQuota
       THEN /\ activeStreams' = activeStreams + 1
            /\ quotaUsed' = quotaUsed + 1
            /\ UNCHANGED <<quotaBreached>>
       ELSE IF BYPASS_QUOTA_OR_ALLOC
            THEN /\ activeStreams' = activeStreams + 1
                 /\ quotaBreached' = TRUE
                 /\ UNCHANGED <<quotaUsed>>
            ELSE UNCHANGED <<activeStreams, quotaUsed, quotaBreached>>
    /\ UNCHANGED <<authState, gatewayConnected, selectedMachine, activeLeases,
                   activeForwards, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, orphanLeases>>

OpenForward ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ selectedMachine \in activeLeases
    /\ activeForwards < MaxForwards
    /\ activeForwards' = activeForwards + 1
    /\ UNCHANGED <<authState, gatewayConnected, selectedMachine, activeLeases,
                   quotaUsed, activeStreams, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

CompleteStream ==
    /\ activeStreams > 0
    /\ activeStreams' = activeStreams - 1
    /\ UNCHANGED <<authState, gatewayConnected, selectedMachine, activeLeases,
                   quotaUsed, activeForwards, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

CloseForward ==
    /\ activeForwards > 0
    /\ activeForwards' = activeForwards - 1
    /\ UNCHANGED <<authState, gatewayConnected, selectedMachine, activeLeases,
                   quotaUsed, activeStreams, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

DeleteMachine(m) ==
    /\ m \in activeLeases
    /\ activeLeases' = activeLeases \ {m}
    /\ selectedMachine' = IF selectedMachine = m THEN "None" ELSE selectedMachine
    /\ UNCHANGED <<authState, gatewayConnected, quotaUsed, activeStreams,
                   activeForwards, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

ExpireCredential ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ authState' = "Expired"
    /\ IF KEEP_SERVICES_ON_EXPIRY
       THEN UNCHANGED <<activeStreams, activeForwards, activeLeases, selectedMachine>>
       ELSE /\ activeStreams' = 0
            /\ activeForwards' = 0
            /\ activeLeases' = {}
            /\ selectedMachine' = "None"
    /\ UNCHANGED <<gatewayConnected, quotaUsed, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

RevokeAccount ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ authState' = "Revoked"
    /\ IF KEEP_SERVICES_ON_EXPIRY
       THEN UNCHANGED <<activeStreams, activeForwards, activeLeases, selectedMachine>>
       ELSE /\ activeStreams' = 0
            /\ activeForwards' = 0
            /\ activeLeases' = {}
            /\ selectedMachine' = "None"
    /\ UNCHANGED <<gatewayConnected, quotaUsed, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached, orphanLeases>>

AttemptDispatchWhileRevokedOrDisconnected ==
    /\ (authState /= "Active" \/ ~gatewayConnected)
    /\ IF ALLOW_IDENTITY_DRIFT_OR_FALLBACK
       THEN /\ fellBackToThisDevice' = TRUE
            /\ sessionIdentity' = "Mutated"
            /\ permissionChecked' = FALSE
       ELSE UNCHANGED <<fellBackToThisDevice, sessionIdentity, permissionChecked>>
    /\ UNCHANGED <<authState, gatewayConnected, selectedMachine, activeLeases,
                   quotaUsed, activeStreams, activeForwards, quotaBreached, orphanLeases>>

GatewayDisconnect ==
    /\ authState = "Active"
    /\ gatewayConnected = TRUE
    /\ gatewayConnected' = FALSE
    /\ IF SKIP_DISCONNECT_CLEANUP
       THEN /\ orphanLeases' = (activeLeases /= {} \/ activeStreams > 0 \/ activeForwards > 0)
            /\ UNCHANGED <<activeLeases, activeStreams, activeForwards, selectedMachine>>
       ELSE /\ activeLeases' = {}
            /\ activeStreams' = 0
            /\ activeForwards' = 0
            /\ selectedMachine' = "None"
            /\ orphanLeases' = FALSE
    /\ UNCHANGED <<authState, quotaUsed, sessionIdentity, permissionChecked,
                   fellBackToThisDevice, quotaBreached>>

ReconnectAndReauthorize ==
    /\ (authState /= "Active" \/ ~gatewayConnected)
    /\ authState' = "Active"
    /\ gatewayConnected' = TRUE
    /\ activeLeases' = {}
    /\ activeStreams' = 0
    /\ activeForwards' = 0
    /\ selectedMachine' = "None"
    /\ quotaUsed' = 0
    /\ orphanLeases' = FALSE
    /\ UNCHANGED <<sessionIdentity, permissionChecked, fellBackToThisDevice, quotaBreached>>

Next ==
    \/ \E m \in Machines : SelectMachine(m)
    \/ \E m \in Machines : AllocateLease(m)
    \/ DispatchService
    \/ OpenForward
    \/ CompleteStream
    \/ CloseForward
    \/ \E m \in Machines : DeleteMachine(m)
    \/ ExpireCredential
    \/ RevokeAccount
    \/ AttemptDispatchWhileRevokedOrDisconnected
    \/ GatewayDisconnect
    \/ ReconnectAndReauthorize

Spec == Init /\ [][Next]_vars

InvSessionIdentityPreserved ==
    /\ sessionIdentity = "SessOwner"
    /\ permissionChecked = TRUE
    /\ fellBackToThisDevice = FALSE

InvQuotaAndAllocationEnforced ==
    /\ quotaBreached = FALSE
    /\ Cardinality(activeLeases) <= MaxLeases

InvExpiredCredentialClosesServices ==
    (authState \in {"Expired", "Revoked"}) =>
        (activeStreams = 0 /\ activeForwards = 0)

InvGatewayDisconnectCleansUp ==
    (~gatewayConnected) =>
        (activeLeases = {} /\ activeStreams = 0 /\ activeForwards = 0 /\ orphanLeases = FALSE)
====
