---- MODULE Apply ----
EXTENDS Naturals

CONSTANTS
    MaxGen,
    MaxInFlight,
    FAULT_ATOMIC,
    FAULT_BROKEN_PUBLISH,
    FAULT_RESTART_HOT_SWAP,
    FAULT_DISPOSE_BEFORE_DRAIN

VARIABLES
    activeGen,
    stagedGen,
    phase,
    diffKind,
    stagedHealth,
    inFlightActive,
    inFlightOld,
    publishedGens,
    disposedGens,
    partialPublish,
    publishedBroken,
    hotSwappedOnRestart,
    disposedWithInFlight

vars == <<
    activeGen, stagedGen, phase, diffKind, stagedHealth,
    inFlightActive, inFlightOld, publishedGens, disposedGens,
    partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
>>

Phases == {"idle", "staging", "validated", "quiescing", "draining"}
DiffKinds == {"none", "live_reload", "restart_required"}
Healths == {"ok", "broken"}

Init ==
    /\ activeGen = 1
    /\ stagedGen = 0
    /\ phase = "idle"
    /\ diffKind = "none"
    /\ stagedHealth = "ok"
    /\ inFlightActive = 0
    /\ inFlightOld = 0
    /\ publishedGens = {1}
    /\ disposedGens = {}
    /\ partialPublish = FALSE
    /\ publishedBroken = FALSE
    /\ hotSwappedOnRestart = FALSE
    /\ disposedWithInFlight = FALSE

StartCall ==
    /\ inFlightActive < MaxInFlight
    /\ phase \in {"idle", "staging", "validated"}
    /\ inFlightActive' = inFlightActive + 1
    /\ UNCHANGED <<
        activeGen, stagedGen, phase, diffKind, stagedHealth,
        inFlightOld, publishedGens, disposedGens,
        partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
       >>

FinishActiveCall ==
    /\ inFlightActive > 0
    /\ inFlightActive' = inFlightActive - 1
    /\ UNCHANGED <<
        activeGen, stagedGen, phase, diffKind, stagedHealth,
        inFlightOld, publishedGens, disposedGens,
        partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
       >>

FinishOldCall ==
    /\ inFlightOld > 0
    /\ inFlightOld' = inFlightOld - 1
    /\ UNCHANGED <<
        activeGen, stagedGen, phase, diffKind, stagedHealth,
        inFlightActive, publishedGens, disposedGens,
        partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
       >>

BeginLiveApply(health) ==
    /\ phase = "idle"
    /\ activeGen < MaxGen
    /\ health \in Healths
    /\ stagedGen' = activeGen + 1
    /\ phase' = "staging"
    /\ diffKind' = "live_reload"
    /\ stagedHealth' = health
    /\ UNCHANGED <<
        activeGen, inFlightActive, inFlightOld, publishedGens, disposedGens,
        partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
       >>

ClassifyRestartRequired ==
    /\ phase = "idle"
    /\ diffKind' = "restart_required"
    /\ IF FAULT_RESTART_HOT_SWAP /\ activeGen < MaxGen THEN
         /\ activeGen' = activeGen + 1
         /\ publishedGens' = publishedGens \union {activeGen + 1}
         /\ hotSwappedOnRestart' = TRUE
       ELSE
         /\ UNCHANGED <<activeGen, publishedGens, hotSwappedOnRestart>>
    /\ UNCHANGED <<
        stagedGen, phase, stagedHealth, inFlightActive, inFlightOld,
        disposedGens, partialPublish, publishedBroken, disposedWithInFlight
       >>

ValidateStaged ==
    /\ phase = "staging"
    /\ diffKind = "live_reload"
    /\ IF stagedHealth = "ok" THEN
         /\ phase' = "validated"
         /\ UNCHANGED <<
              activeGen, stagedGen, diffKind, stagedHealth,
              inFlightActive, inFlightOld, publishedGens, disposedGens,
              partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
            >>
       ELSE IF FAULT_BROKEN_PUBLISH THEN
         /\ activeGen' = stagedGen
         /\ publishedGens' = publishedGens \union {stagedGen}
         /\ publishedBroken' = TRUE
         /\ stagedGen' = 0
         /\ phase' = "idle"
         /\ diffKind' = "none"
         /\ UNCHANGED <<
              stagedHealth, inFlightActive, inFlightOld, disposedGens,
              partialPublish, hotSwappedOnRestart, disposedWithInFlight
            >>
       ELSE
         /\ stagedGen' = 0
         /\ phase' = "idle"
         /\ diffKind' = "none"
         /\ stagedHealth' = "ok"
         /\ UNCHANGED <<
              activeGen, inFlightActive, inFlightOld, publishedGens, disposedGens,
              partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
            >>

BeginQuiesce ==
    /\ phase = "validated"
    /\ phase' = "quiescing"
    /\ UNCHANGED <<
        activeGen, stagedGen, diffKind, stagedHealth,
        inFlightActive, inFlightOld, publishedGens, disposedGens,
        partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
       >>

PublishGeneration ==
    /\ phase = "quiescing"
    /\ IF FAULT_ATOMIC THEN
         /\ partialPublish' = TRUE
         /\ activeGen' = stagedGen
         /\ stagedGen' = 0
         /\ phase' = "idle"
         /\ diffKind' = "none"
         /\ UNCHANGED <<
              stagedHealth, inFlightActive, inFlightOld, publishedGens, disposedGens,
              publishedBroken, hotSwappedOnRestart, disposedWithInFlight
            >>
       ELSE
         /\ activeGen' = stagedGen
         /\ publishedGens' = publishedGens \union {stagedGen}
         /\ inFlightOld' = inFlightOld + inFlightActive
         /\ inFlightActive' = 0
         /\ stagedGen' = 0
         /\ phase' = "draining"
         /\ diffKind' = "none"
         /\ UNCHANGED <<
              stagedHealth, disposedGens, partialPublish,
              publishedBroken, hotSwappedOnRestart, disposedWithInFlight
            >>

DisposeSuperseded ==
    /\ phase = "draining"
    /\ IF FAULT_DISPOSE_BEFORE_DRAIN /\ inFlightOld > 0 THEN
         /\ disposedGens' = disposedGens \union {activeGen - 1}
         /\ disposedWithInFlight' = TRUE
         /\ phase' = "idle"
         /\ UNCHANGED <<
              activeGen, stagedGen, diffKind, stagedHealth,
              inFlightActive, inFlightOld, publishedGens,
              partialPublish, publishedBroken, hotSwappedOnRestart
            >>
       ELSE
         /\ inFlightOld = 0
         /\ disposedGens' = disposedGens \union {activeGen - 1}
         /\ phase' = "idle"
         /\ UNCHANGED <<
              activeGen, stagedGen, diffKind, stagedHealth,
              inFlightActive, inFlightOld, publishedGens,
              partialPublish, publishedBroken, hotSwappedOnRestart, disposedWithInFlight
            >>

Next ==
    \/ StartCall
    \/ FinishActiveCall
    \/ FinishOldCall
    \/ \E h \in Healths : BeginLiveApply(h)
    \/ ClassifyRestartRequired
    \/ ValidateStaged
    \/ BeginQuiesce
    \/ PublishGeneration
    \/ DisposeSuperseded

Spec == Init /\ [][Next]_vars

InvAtomicPublication ==
    /\ ~partialPublish
    /\ activeGen \in publishedGens

InvBrokenNeverPublishes ==
    ~publishedBroken

InvRestartRequiredNeverHotSwaps ==
    ~hotSwappedOnRestart

InvDrainedBeforeDispose ==
    /\ ~disposedWithInFlight
    /\ ~(activeGen \in disposedGens)
====
