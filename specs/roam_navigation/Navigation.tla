---------------------------- MODULE Navigation ----------------------------
EXTENDS Integers

CONSTANTS
    MaxGen,
    MaxSubs,
    BUG_STALE_SCOPE,
    BUG_FAULT_BLANKS_PAGE,
    BUG_LEAK_SUBSCRIPTION,
    BUG_IGNORE_GENERATION

Urls == {"root", "home", "alpha", "beta", "unknown"}

ExpectedScope(u) ==
    IF u = "unknown" THEN "unknown_fallback" ELSE u

VARIABLES
    url,
    mountedScope,
    pageAlive,
    facetFaulted,
    serverGen,
    clientGen,
    linkState,
    mountedSubs,
    activeSubs

vars == <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen, linkState, mountedSubs, activeSubs>>

Init ==
    /\ url = "root"
    /\ mountedScope = "root"
    /\ pageAlive = TRUE
    /\ facetFaulted = FALSE
    /\ serverGen = 1
    /\ clientGen = 1
    /\ linkState = "connected"
    /\ mountedSubs = 0
    /\ activeSubs = 0

Navigate(nextUrl) ==
    /\ nextUrl \in Urls
    /\ nextUrl /= url
    /\ url' = nextUrl
    /\ mountedScope' = IF BUG_STALE_SCOPE THEN mountedScope ELSE ExpectedScope(nextUrl)
    /\ facetFaulted' = FALSE
    /\ UNCHANGED <<pageAlive, serverGen, clientGen, linkState, mountedSubs, activeSubs>>

MountFacetSub ==
    /\ linkState = "connected"
    /\ mountedSubs < MaxSubs
    /\ activeSubs < MaxSubs
    /\ mountedSubs' = mountedSubs + 1
    /\ activeSubs' = activeSubs + 1
    /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen, linkState>>

UnmountFacetSub ==
    /\ mountedSubs > 0
    /\ mountedSubs' = mountedSubs - 1
    /\ activeSubs' = IF BUG_LEAK_SUBSCRIPTION THEN activeSubs ELSE activeSubs - 1
    /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen, linkState>>

ThrowingFacetFault ==
    /\ linkState = "connected"
    /\ facetFaulted' = TRUE
    /\ pageAlive' = IF BUG_FAULT_BLANKS_PAGE THEN FALSE ELSE pageAlive
    /\ mountedSubs' = 0
    /\ activeSubs' = IF BUG_LEAK_SUBSCRIPTION THEN activeSubs ELSE 0
    /\ UNCHANGED <<url, mountedScope, serverGen, clientGen, linkState>>

NetworkDisconnect ==
    /\ linkState = "connected"
    /\ linkState' = "disconnected"
    /\ mountedSubs' = 0
    /\ activeSubs' = IF BUG_LEAK_SUBSCRIPTION THEN activeSubs ELSE 0
    /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen>>

NetworkReconnect ==
    /\ linkState = "disconnected"
    /\ IF clientGen = serverGen
       THEN /\ linkState' = "connected"
            /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen, mountedSubs, activeSubs>>
       ELSE /\ linkState' = "outdated"
            /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, serverGen, clientGen, mountedSubs, activeSubs>>

ServerGenerationBump ==
    /\ serverGen < MaxGen
    /\ serverGen' = serverGen + 1
    /\ IF BUG_IGNORE_GENERATION
       THEN UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, clientGen, linkState, mountedSubs, activeSubs>>
       ELSE /\ linkState' = "outdated"
            /\ mountedSubs' = 0
            /\ activeSubs' = 0
            /\ UNCHANGED <<url, mountedScope, pageAlive, facetFaulted, clientGen>>

ReloadOutdatedTab ==
    /\ linkState = "outdated"
    /\ clientGen' = serverGen
    /\ linkState' = "connected"
    /\ facetFaulted' = FALSE
    /\ mountedSubs' = 0
    /\ activeSubs' = 0
    /\ UNCHANGED <<url, mountedScope, pageAlive, serverGen>>

Next ==
    \/ \E u \in Urls : Navigate(u)
    \/ MountFacetSub
    \/ UnmountFacetSub
    \/ ThrowingFacetFault
    \/ NetworkDisconnect
    \/ NetworkReconnect
    \/ ServerGenerationBump
    \/ ReloadOutdatedTab

Spec == Init /\ [][Next]_vars

InvScopeMatchesUrl ==
    mountedScope = ExpectedScope(url)

InvFaultKeepsWorkingPage ==
    pageAlive = TRUE

InvNoStaleSubscriptionLeak ==
    activeSubs = mountedSubs

InvGenerationMatchesLink ==
    (linkState = "connected") => (clientGen = serverGen)

=============================================================================
