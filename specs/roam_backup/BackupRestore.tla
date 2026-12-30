---- MODULE BackupRestore ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Targets,
    CarryOverKeys,
    MaxEpoch,
    BugTornSnapshot,
    BugSkipVerify,
    BugActivateWithoutLock,
    BugLeakUnrequestedCarryOver

VARIABLES
    writerEpoch,
    targetEpoch,
    snapActive,
    snapEpoch,
    snapCaptured,
    backupValid,
    backupEpoch,
    backupCaptured,
    backupVerified,
    backupKeyOk,
    backupVersionOk,
    instanceLocked,
    restorePhase,
    stagedEpoch,
    stagedVerified,
    stagedCarryOver,
    liveEpoch,
    liveCarryOver,
    livePartial

vars == <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
          backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk, backupVersionOk,
          instanceLocked, restorePhase, stagedEpoch, stagedVerified, stagedCarryOver,
          liveEpoch, liveCarryOver, livePartial>>

TypeOK ==
    /\ writerEpoch \in 1..MaxEpoch
    /\ targetEpoch \in [Targets -> 1..MaxEpoch]
    /\ snapActive \in BOOLEAN
    /\ snapEpoch \in 0..MaxEpoch
    /\ snapCaptured \in [Targets -> 0..MaxEpoch]
    /\ backupValid \in BOOLEAN
    /\ backupEpoch \in 0..MaxEpoch
    /\ backupCaptured \in [Targets -> 0..MaxEpoch]
    /\ backupVerified \in BOOLEAN
    /\ backupKeyOk \in BOOLEAN
    /\ backupVersionOk \in BOOLEAN
    /\ instanceLocked \in BOOLEAN
    /\ restorePhase \in {"idle", "staged", "activated"}
    /\ stagedEpoch \in 0..MaxEpoch
    /\ stagedVerified \in BOOLEAN
    /\ stagedCarryOver \subseteq CarryOverKeys
    /\ liveEpoch \in 1..MaxEpoch
    /\ liveCarryOver \subseteq CarryOverKeys
    /\ livePartial \in BOOLEAN

Init ==
    /\ writerEpoch = 1
    /\ targetEpoch = [t \in Targets |-> 1]
    /\ snapActive = FALSE
    /\ snapEpoch = 0
    /\ snapCaptured = [t \in Targets |-> 0]
    /\ backupValid = FALSE
    /\ backupEpoch = 0
    /\ backupCaptured = [t \in Targets |-> 0]
    /\ backupVerified = FALSE
    /\ backupKeyOk = TRUE
    /\ backupVersionOk = TRUE
    /\ instanceLocked = FALSE
    /\ restorePhase = "idle"
    /\ stagedEpoch = 0
    /\ stagedVerified = FALSE
    /\ stagedCarryOver = {}
    /\ liveEpoch = 1
    /\ liveCarryOver = {}
    /\ livePartial = FALSE

ConcurrentWrite ==
    /\ writerEpoch < MaxEpoch
    /\ (~snapActive \/ BugTornSnapshot)
    /\ writerEpoch' = writerEpoch + 1
    /\ targetEpoch' = [t \in Targets |-> writerEpoch + 1]
    /\ UNCHANGED <<snapActive, snapEpoch, snapCaptured, backupValid, backupEpoch, backupCaptured,
                   backupVerified, backupKeyOk, backupVersionOk, instanceLocked,
                   restorePhase, stagedEpoch, stagedVerified, stagedCarryOver, liveEpoch,
                   liveCarryOver, livePartial>>

StartSnapshotBarrier ==
    /\ ~snapActive
    /\ snapActive' = TRUE
    /\ snapEpoch' = writerEpoch
    /\ snapCaptured' = [t \in Targets |-> 0]
    /\ UNCHANGED <<writerEpoch, targetEpoch, backupValid, backupEpoch, backupCaptured,
                   backupVerified, backupKeyOk, backupVersionOk, instanceLocked,
                   restorePhase, stagedEpoch, stagedVerified, stagedCarryOver, liveEpoch,
                   liveCarryOver, livePartial>>

CaptureTarget(t) ==
    /\ snapActive
    /\ snapCaptured[t] = 0
    /\ snapCaptured' = [snapCaptured EXCEPT ![t] = targetEpoch[t]]
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, instanceLocked, restorePhase, stagedEpoch, stagedVerified,
                   stagedCarryOver, liveEpoch, liveCarryOver, livePartial>>

FinishSnapshotBarrier ==
    /\ snapActive
    /\ \A t \in Targets : snapCaptured[t] > 0
    /\ snapActive' = FALSE
    /\ backupValid' = TRUE
    /\ backupEpoch' = snapEpoch
    /\ backupCaptured' = snapCaptured
    /\ backupVerified' = FALSE
    /\ backupKeyOk' = TRUE
    /\ backupVersionOk' = TRUE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapEpoch, snapCaptured,
                   instanceLocked, restorePhase, stagedEpoch, stagedVerified, stagedCarryOver,
                   liveEpoch, liveCarryOver, livePartial>>

CorruptBackup ==
    /\ backupValid
    /\ \/ (backupKeyOk' = FALSE /\ UNCHANGED backupVersionOk)
       \/ (backupVersionOk' = FALSE /\ UNCHANGED backupKeyOk)
    /\ backupVerified' = FALSE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, instanceLocked, restorePhase,
                   stagedEpoch, stagedVerified, stagedCarryOver, liveEpoch, liveCarryOver, livePartial>>

VerifyBackup ==
    /\ backupValid
    /\ backupKeyOk
    /\ backupVersionOk
    /\ backupVerified' = TRUE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupKeyOk, backupVersionOk,
                   instanceLocked, restorePhase, stagedEpoch, stagedVerified, stagedCarryOver,
                   liveEpoch, liveCarryOver, livePartial>>

StageRestore(requested) ==
    /\ backupValid
    /\ restorePhase = "idle"
    /\ (backupVerified \/ BugSkipVerify)
    /\ requested \subseteq CarryOverKeys
    /\ restorePhase' = "staged"
    /\ stagedEpoch' = backupEpoch
    /\ stagedVerified' = (backupVerified /\ backupKeyOk /\ backupVersionOk)
    /\ stagedCarryOver' = IF BugLeakUnrequestedCarryOver
                          THEN CarryOverKeys
                          ELSE requested
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, instanceLocked, liveEpoch, liveCarryOver, livePartial>>

AcquireInstanceLock ==
    /\ ~instanceLocked
    /\ instanceLocked' = TRUE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, restorePhase, stagedEpoch, stagedVerified, stagedCarryOver,
                   liveEpoch, liveCarryOver, livePartial>>

ReleaseInstanceLock ==
    /\ instanceLocked
    /\ instanceLocked' = FALSE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, restorePhase, stagedEpoch, stagedVerified, stagedCarryOver,
                   liveEpoch, liveCarryOver, livePartial>>

ActivateRestore ==
    /\ restorePhase = "staged"
    /\ (instanceLocked \/ BugActivateWithoutLock)
    /\ restorePhase' = "activated"
    /\ liveEpoch' = stagedEpoch
    /\ liveCarryOver' = stagedCarryOver
    /\ livePartial' = IF instanceLocked THEN FALSE ELSE TRUE
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, instanceLocked, stagedEpoch, stagedVerified, stagedCarryOver>>

AbortOrCrashStaged ==
    /\ restorePhase = "staged"
    /\ restorePhase' = "idle"
    /\ stagedEpoch' = 0
    /\ stagedVerified' = FALSE
    /\ stagedCarryOver' = {}
    /\ UNCHANGED <<writerEpoch, targetEpoch, snapActive, snapEpoch, snapCaptured,
                   backupValid, backupEpoch, backupCaptured, backupVerified, backupKeyOk,
                   backupVersionOk, instanceLocked, liveEpoch, liveCarryOver, livePartial>>

Next ==
    \/ ConcurrentWrite
    \/ StartSnapshotBarrier
    \/ \E t \in Targets : CaptureTarget(t)
    \/ FinishSnapshotBarrier
    \/ CorruptBackup
    \/ VerifyBackup
    \/ \E req \in SUBSET (CarryOverKeys \ {"unrequested"}) : StageRestore(req)
    \/ AcquireInstanceLock
    \/ ReleaseInstanceLock
    \/ ActivateRestore
    \/ AbortOrCrashStaged

Spec == Init /\ [][Next]_vars

InvSnapshotConsistent ==
    backupValid => \A t \in Targets : backupCaptured[t] = backupEpoch

InvChecksumAndVersionVerified ==
    (restorePhase \in {"staged", "activated"}) => stagedVerified

InvAtomicActivationUnderLock ==
    ~livePartial

InvCarryOverExplicitOnly ==
    /\ "unrequested" \notin stagedCarryOver
    /\ "unrequested" \notin liveCarryOver

====
