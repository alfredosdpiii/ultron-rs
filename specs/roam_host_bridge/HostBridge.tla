----------------------------- MODULE HostBridge -----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Hosts,
    Caps,
    ALLOW_UNBOUND_SOURCE,
    ALLOW_UNKNOWN_MUTATION,
    ALLOW_STALE_SIGNIN,
    ALLOW_STANDALONE_ERROR

VARIABLES
    mode,
    hostKind,
    boundSource,
    capabilities,
    signedIn,
    revoked,
    phoneRailOverride,
    spoofedAccepted,
    unknownMutated,
    standaloneError

vars == <<
    mode,
    hostKind,
    boundSource,
    capabilities,
    signedIn,
    revoked,
    phoneRailOverride,
    spoofedAccepted,
    unknownMutated,
    standaloneError
>>

Modes == {"standalone", "handshaking", "connected", "disconnected"}
Sources == {"none", "trusted", "spoofed"}
HostKinds == {"standalone"} \cup Hosts

Init ==
    /\ mode \in {"standalone", "handshaking"}
    /\ hostKind = "standalone"
    /\ boundSource = IF mode = "handshaking" THEN "trusted" ELSE "none"
    /\ capabilities = {}
    /\ signedIn = FALSE
    /\ revoked = FALSE
    /\ phoneRailOverride = FALSE
    /\ spoofedAccepted = FALSE
    /\ unknownMutated = FALSE
    /\ standaloneError = FALSE

Handshake(h, caps) ==
    /\ mode \in {"handshaking", "disconnected"}
    /\ boundSource = "trusted"
    /\ h \in Hosts
    /\ caps \subseteq Caps
    /\ mode' = "connected"
    /\ hostKind' = h
    /\ capabilities' = caps
    /\ signedIn' = FALSE
    /\ revoked' = FALSE
    /\ phoneRailOverride' = FALSE
    /\ UNCHANGED <<boundSource, spoofedAccepted, unknownMutated, standaloneError>>

AddCapabilities(extra) ==
    /\ mode = "connected"
    /\ extra \subseteq Caps
    /\ capabilities' = capabilities \cup extra
    /\ UNCHANGED <<mode, hostKind, boundSource, signedIn, revoked, phoneRailOverride,
                   spoofedAccepted, unknownMutated, standaloneError>>

SpoofedFrameAttempt ==
    /\ mode \in {"handshaking", "connected"}
    /\ IF ALLOW_UNBOUND_SOURCE THEN
         /\ spoofedAccepted' = TRUE
         /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, signedIn, revoked,
                        phoneRailOverride, unknownMutated, standaloneError>>
       ELSE
         UNCHANGED vars

UnknownOrUnnegotiatedMessage ==
    /\ mode = "connected"
    /\ IF ALLOW_UNKNOWN_MUTATION THEN
         /\ unknownMutated' = TRUE
         /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, signedIn, revoked,
                        phoneRailOverride, spoofedAccepted, standaloneError>>
       ELSE
         UNCHANGED vars

HostSignIn ==
    /\ mode = "connected"
    /\ "hostSignIn" \in capabilities
    /\ signedIn' = TRUE
    /\ revoked' = FALSE
    /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, phoneRailOverride,
                   spoofedAccepted, unknownMutated, standaloneError>>

HostRevoke ==
    /\ mode = "connected"
    /\ "hostSignIn" \in capabilities
    /\ signedIn = TRUE
    /\ revoked' = TRUE
    /\ signedIn' = IF ALLOW_STALE_SIGNIN THEN TRUE ELSE FALSE
    /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, phoneRailOverride,
                   spoofedAccepted, unknownMutated, standaloneError>>

ApplyPhoneRail ==
    /\ mode = "connected"
    /\ "phoneRailOverride" \in capabilities
    /\ phoneRailOverride' = ~phoneRailOverride
    /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, signedIn, revoked,
                   spoofedAccepted, unknownMutated, standaloneError>>

HostDisconnect ==
    /\ mode = "connected"
    /\ mode' = "disconnected"
    /\ capabilities' = {}
    /\ phoneRailOverride' = FALSE
    /\ revoked' = IF signedIn THEN TRUE ELSE revoked
    /\ signedIn' = IF ALLOW_STALE_SIGNIN /\ signedIn THEN TRUE ELSE FALSE
    /\ UNCHANGED <<hostKind, boundSource, spoofedAccepted, unknownMutated, standaloneError>>

StandaloneNavigateFallback ==
    /\ mode = "standalone"
    /\ IF ALLOW_STANDALONE_ERROR THEN
         /\ standaloneError' = TRUE
         /\ UNCHANGED <<mode, hostKind, boundSource, capabilities, signedIn, revoked,
                        phoneRailOverride, spoofedAccepted, unknownMutated>>
       ELSE
         UNCHANGED vars

Next ==
    \/ \E h \in Hosts, caps \in SUBSET Caps : Handshake(h, caps)
    \/ \E extra \in SUBSET Caps : AddCapabilities(extra)
    \/ SpoofedFrameAttempt
    \/ UnknownOrUnnegotiatedMessage
    \/ HostSignIn
    \/ HostRevoke
    \/ ApplyPhoneRail
    \/ HostDisconnect
    \/ StandaloneNavigateFallback

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ mode \in Modes
    /\ hostKind \in HostKinds
    /\ boundSource \in Sources
    /\ capabilities \subseteq Caps
    /\ signedIn \in BOOLEAN
    /\ revoked \in BOOLEAN
    /\ phoneRailOverride \in BOOLEAN
    /\ spoofedAccepted \in BOOLEAN
    /\ unknownMutated \in BOOLEAN
    /\ standaloneError \in BOOLEAN

InvSourceWindowBound ==
    /\ spoofedAccepted = FALSE
    /\ (mode = "connected" => boundSource = "trusted")

InvUnknownMessageIgnored ==
    unknownMutated = FALSE

InvHostSignInRevocationPropagates ==
    /\ (revoked => signedIn = FALSE)
    /\ (mode # "connected" => signedIn = FALSE)

InvStandaloneFallbackSafe ==
    mode = "standalone" =>
        /\ hostKind = "standalone"
        /\ capabilities = {}
        /\ phoneRailOverride = FALSE
        /\ standaloneError = FALSE

=============================================================================
