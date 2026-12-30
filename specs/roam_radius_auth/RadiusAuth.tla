---- MODULE RadiusAuth ----
EXTENDS Naturals

CONSTANTS
    ALLOW_WRONG_INSTANCE,
    KEEP_RELAY_ON_LOGOUT,
    REVOKE_LOCAL_ON_LOGOUT,
    REQUIRE_OPTIONAL_OFFERS

VARIABLES
    radiusState,          \* "SignedOut" | "PendingCallback" | "Connected" | "Reconnecting"
    selectedInst,         \* "None" | "InstA" | "InstB"
    reachedInst,          \* "None" | "InstA" | "InstB"
    relayActive,          \* BOOLEAN
    localSessionActive,   \* BOOLEAN
    optionalOffersPresent,\* BOOLEAN
    pluginLoaded,         \* BOOLEAN
    relayEpoch,           \* 0..2
    attempts              \* 0..2

vars == <<radiusState, selectedInst, reachedInst, relayActive,
          localSessionActive, optionalOffersPresent, pluginLoaded,
          relayEpoch, attempts>>

Insts == {"InstA", "InstB"}

Init ==
    /\ radiusState = "SignedOut"
    /\ selectedInst = "None"
    /\ reachedInst = "None"
    /\ relayActive = FALSE
    /\ localSessionActive = TRUE
    /\ optionalOffersPresent \in {TRUE, FALSE}
    /\ pluginLoaded = IF REQUIRE_OPTIONAL_OFFERS THEN optionalOffersPresent ELSE TRUE
    /\ relayEpoch = 0
    /\ attempts = 0

StartLogin ==
    /\ radiusState = "SignedOut"
    /\ pluginLoaded = TRUE
    /\ radiusState' = "PendingCallback"
    /\ UNCHANGED <<selectedInst, reachedInst, relayActive, localSessionActive,
                   optionalOffersPresent, pluginLoaded, relayEpoch, attempts>>

CompleteCallback(inst) ==
    /\ radiusState = "PendingCallback"
    /\ inst \in Insts
    /\ relayEpoch < 2
    /\ radiusState' = "Connected"
    /\ selectedInst' = inst
    /\ reachedInst' = "None"
    /\ relayActive' = TRUE
    /\ relayEpoch' = relayEpoch + 1
    /\ attempts' = 0
    /\ UNCHANGED <<localSessionActive, optionalOffersPresent, pluginLoaded>>

SelectInstallation(inst) ==
    /\ radiusState = "Connected"
    /\ inst \in Insts
    /\ inst # selectedInst
    /\ selectedInst' = inst
    /\ reachedInst' = "None"
    /\ UNCHANGED <<radiusState, relayActive, localSessionActive,
                   optionalOffersPresent, pluginLoaded, relayEpoch, attempts>>

RemoteBrowserVisit(inst) ==
    /\ radiusState = "Connected"
    /\ relayActive = TRUE
    /\ inst \in Insts
    /\ (inst = selectedInst \/ ALLOW_WRONG_INSTANCE)
    /\ reachedInst' = inst
    /\ UNCHANGED <<radiusState, selectedInst, relayActive, localSessionActive,
                   optionalOffersPresent, pluginLoaded, relayEpoch, attempts>>

RelayDrop ==
    /\ radiusState = "Connected"
    /\ attempts < 2
    /\ radiusState' = "Reconnecting"
    /\ relayActive' = FALSE
    /\ reachedInst' = "None"
    /\ attempts' = attempts + 1
    /\ UNCHANGED <<selectedInst, localSessionActive, optionalOffersPresent,
                   pluginLoaded, relayEpoch>>

RelayReconnect ==
    /\ radiusState = "Reconnecting"
    /\ selectedInst \in Insts
    /\ relayEpoch < 2
    /\ radiusState' = "Connected"
    /\ relayActive' = TRUE
    /\ relayEpoch' = relayEpoch + 1
    /\ attempts' = 0
    /\ UNCHANGED <<selectedInst, reachedInst, localSessionActive,
                   optionalOffersPresent, pluginLoaded>>

RadiusLogout ==
    /\ radiusState \in {"PendingCallback", "Connected", "Reconnecting"}
    /\ radiusState' = "SignedOut"
    /\ selectedInst' = "None"
    /\ reachedInst' = "None"
    /\ relayActive' = IF KEEP_RELAY_ON_LOGOUT THEN TRUE ELSE FALSE
    /\ localSessionActive' = IF REVOKE_LOCAL_ON_LOGOUT THEN FALSE ELSE localSessionActive
    /\ attempts' = 0
    /\ UNCHANGED <<optionalOffersPresent, pluginLoaded, relayEpoch>>

ToggleOptionalOffers ==
    /\ optionalOffersPresent' = ~optionalOffersPresent
    /\ pluginLoaded' = IF REQUIRE_OPTIONAL_OFFERS THEN optionalOffersPresent' ELSE TRUE
    /\ UNCHANGED <<radiusState, selectedInst, reachedInst, relayActive,
                   localSessionActive, relayEpoch, attempts>>

Next ==
    \/ StartLogin
    \/ \E inst \in Insts : CompleteCallback(inst)
    \/ \E inst \in Insts : SelectInstallation(inst)
    \/ \E inst \in Insts : RemoteBrowserVisit(inst)
    \/ RelayDrop
    \/ RelayReconnect
    \/ RadiusLogout
    \/ ToggleOptionalOffers

Spec == Init /\ [][Next]_vars

InvSelectedInstallationOnly ==
    reachedInst # "None" => reachedInst = selectedInst

InvLogoutDisablesRelay ==
    radiusState = "SignedOut" => ~relayActive

InvAccountSignOutDistinctFromLocalSession ==
    localSessionActive = TRUE

InvOptionalOffersSafe ==
    pluginLoaded = TRUE

====
