---- MODULE Admission ----
EXTENDS FiniteSets

CONSTANTS
    PublicHosts,
    ALLOW_REMOTE_LOCAL_PROMOTION,
    ALLOW_UNLISTED_HOST,
    SKIP_ORIGIN_CHECK,
    IGNORE_REVOCATION

LocalHost == "local"
UnlistedHost == "unlisted"
AllHosts == PublicHosts \cup {LocalHost, UnlistedHost}
ReqKinds == {"http", "ws"}
PeerClasses == {"loopback", "external"}

VARIABLES
    running,
    publicHosts,
    tempHosts,
    revokedHosts,
    openLinks,
    lastAdmitted

vars == <<running, publicHosts, tempHosts, revokedHosts, openLinks, lastAdmitted>>

NoDecision == [
    admitted |-> FALSE,
    reqKind |-> "http",
    peer |-> "loopback",
    host |-> LocalHost,
    originOk |-> TRUE,
    forwarded |-> FALSE,
    wasListed |-> TRUE,
    wasRevoked |-> FALSE
]

Init ==
    /\ running = TRUE
    /\ publicHosts = {}
    /\ tempHosts = {}
    /\ revokedHosts = {}
    /\ openLinks = {}
    /\ lastAdmitted = NoDecision

AddPublicHost(h) ==
    /\ running
    /\ h \in PublicHosts
    /\ publicHosts' = publicHosts \cup {h}
    /\ revokedHosts' = revokedHosts \ {h}
    /\ UNCHANGED <<running, tempHosts, openLinks, lastAdmitted>>

RemovePublicHost(h) ==
    /\ running
    /\ h \in publicHosts
    /\ publicHosts' = publicHosts \ {h}
    /\ UNCHANGED <<running, tempHosts, revokedHosts, openLinks, lastAdmitted>>

AddTempHost(h) ==
    /\ running
    /\ h \in PublicHosts
    /\ tempHosts' = tempHosts \cup {h}
    /\ revokedHosts' = revokedHosts \ {h}
    /\ UNCHANGED <<running, publicHosts, openLinks, lastAdmitted>>

ExpireTempHost(h) ==
    /\ running
    /\ h \in tempHosts
    /\ tempHosts' = tempHosts \ {h}
    /\ UNCHANGED <<running, publicHosts, revokedHosts, openLinks, lastAdmitted>>

RevokeHost(h) ==
    /\ running
    /\ h \in PublicHosts
    /\ publicHosts' = publicHosts \ {h}
    /\ tempHosts' = tempHosts \ {h}
    /\ revokedHosts' = revokedHosts \cup {h}
    /\ openLinks' = IF IGNORE_REVOCATION THEN openLinks ELSE openLinks \ {h}
    /\ UNCHANGED <<running, lastAdmitted>>

Restart ==
    /\ running
    /\ tempHosts' = {}
    /\ openLinks' = {}
    /\ lastAdmitted' = NoDecision
    /\ UNCHANGED <<running, publicHosts, revokedHosts>>

Stop ==
    /\ running
    /\ running' = FALSE
    /\ tempHosts' = {}
    /\ openLinks' = {}
    /\ lastAdmitted' = NoDecision
    /\ UNCHANGED <<publicHosts, revokedHosts>>

Start ==
    /\ ~running
    /\ running' = TRUE
    /\ lastAdmitted' = NoDecision
    /\ UNCHANGED <<publicHosts, tempHosts, revokedHosts, openLinks>>

EvaluateRequest(reqKind, peer, host, originOk, forwarded) ==
    /\ running
    /\ reqKind \in ReqKinds
    /\ peer \in PeerClasses
    /\ host \in AllHosts
    /\ originOk \in BOOLEAN
    /\ forwarded \in BOOLEAN
    /\ LET isLocal == host = LocalHost
           isListed == host \in (publicHosts \cup tempHosts)
           isRevoked == host \in revokedHosts
           localPeerOk == (peer = "loopback" /\ ~forwarded) \/ ALLOW_REMOTE_LOCAL_PROMOTION
           originGate == (reqKind = "http") \/ originOk \/ SKIP_ORIGIN_CHECK
           publicGate ==
               IF isRevoked THEN IGNORE_REVOCATION
               ELSE IF isListed THEN TRUE
               ELSE ALLOW_UNLISTED_HOST
           admitted ==
               IF isLocal THEN localPeerOk /\ originGate
               ELSE publicGate /\ originGate
       IN /\ lastAdmitted' = [
                admitted |-> admitted,
                reqKind |-> reqKind,
                peer |-> peer,
                host |-> host,
                originOk |-> originOk,
                forwarded |-> forwarded,
                wasListed |-> isListed,
                wasRevoked |-> isRevoked
             ]
          /\ openLinks' = IF admitted /\ reqKind = "ws" THEN openLinks \cup {host} ELSE openLinks
          /\ UNCHANGED <<running, publicHosts, tempHosts, revokedHosts>>

Next ==
    \/ \E h \in PublicHosts :
        \/ AddPublicHost(h)
        \/ RemovePublicHost(h)
        \/ AddTempHost(h)
        \/ ExpireTempHost(h)
        \/ RevokeHost(h)
    \/ Restart
    \/ Stop
    \/ Start
    \/ \E rk \in ReqKinds, p \in PeerClasses, h \in AllHosts, ok \in BOOLEAN, fwd \in BOOLEAN :
        EvaluateRequest(rk, p, h, ok, fwd)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ running \in BOOLEAN
    /\ publicHosts \subseteq PublicHosts
    /\ tempHosts \subseteq PublicHosts
    /\ revokedHosts \subseteq PublicHosts
    /\ openLinks \subseteq AllHosts

InvNoRemoteLocalPromotion ==
    (lastAdmitted.admitted /\ lastAdmitted.host = LocalHost)
        => (lastAdmitted.peer = "loopback" /\ ~lastAdmitted.forwarded)

InvUnlistedDenied ==
    (lastAdmitted.admitted /\ lastAdmitted.host # LocalHost /\ ~lastAdmitted.wasRevoked)
        => lastAdmitted.wasListed

InvOriginMatchesHost ==
    (lastAdmitted.admitted /\ lastAdmitted.reqKind = "ws")
        => lastAdmitted.originOk

InvRevokedHostBlocked ==
    /\ (lastAdmitted.admitted => ~lastAdmitted.wasRevoked)
    /\ (openLinks \cap revokedHosts = {})

====
