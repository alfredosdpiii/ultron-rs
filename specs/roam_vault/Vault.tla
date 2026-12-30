------------------------------ MODULE Vault ------------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Vaults,
    Secrets,
    BugDropSourceBeforeFlip,
    BugFlipOnFailedMigration,
    BugAcceptWrongRecovery,
    BugLeakPlaintext

VARIABLES
    activeVault,
    sourceVault,
    targetVault,
    stage,
    liveKeys,
    rowPresent,
    verifiedTarget,
    restoredFp,
    publishedPlaintext

vars == <<
    activeVault,
    sourceVault,
    targetVault,
    stage,
    liveKeys,
    rowPresent,
    verifiedTarget,
    restoredFp,
    publishedPlaintext
>>

Stages == {"Idle", "Copied", "Verified", "Aborted"}

Init ==
    /\ activeVault = "file"
    /\ sourceVault = "file"
    /\ targetVault = "none"
    /\ stage = "Idle"
    /\ liveKeys = {"file", "keychain"}
    /\ rowPresent = [v \in Vaults |-> IF v = "file" THEN Secrets ELSE {}]
    /\ verifiedTarget = FALSE
    /\ restoredFp = "none"
    /\ publishedPlaintext = FALSE

StartCopy(dst) ==
    /\ stage = "Idle"
    /\ dst \in Vaults
    /\ dst # activeVault
    /\ dst \in liveKeys
    /\ sourceVault' = activeVault
    /\ targetVault' = dst
    /\ stage' = "Copied"
    /\ verifiedTarget' = FALSE
    /\ IF BugDropSourceBeforeFlip
       THEN rowPresent' = [rowPresent EXCEPT ![activeVault] = {}, ![dst] = {}]
       ELSE rowPresent' = [rowPresent EXCEPT ![dst] = rowPresent[activeVault]]
    /\ UNCHANGED <<activeVault, liveKeys, restoredFp, publishedPlaintext>>

VerifyCopy ==
    /\ stage = "Copied"
    /\ targetVault \in liveKeys
    /\ rowPresent[targetVault] = Secrets
    /\ stage' = "Verified"
    /\ verifiedTarget' = TRUE
    /\ UNCHANGED <<activeVault, sourceVault, targetVault, liveKeys, rowPresent, restoredFp, publishedPlaintext>>

AbortMigration ==
    /\ stage \in {"Copied", "Verified"}
    /\ stage' = "Aborted"
    /\ verifiedTarget' = FALSE
    /\ IF BugFlipOnFailedMigration
       THEN /\ activeVault' = targetVault
            /\ rowPresent' = [rowPresent EXCEPT ![targetVault] = Secrets]
       ELSE /\ activeVault' = sourceVault
            /\ rowPresent' = [rowPresent EXCEPT ![targetVault] = {}]
    /\ UNCHANGED <<sourceVault, targetVault, liveKeys, restoredFp, publishedPlaintext>>

ResetAborted ==
    /\ stage = "Aborted"
    /\ stage' = "Idle"
    /\ targetVault' = "none"
    /\ sourceVault' = activeVault
    /\ UNCHANGED <<activeVault, liveKeys, rowPresent, verifiedTarget, restoredFp, publishedPlaintext>>

FlipAndRetire ==
    /\ stage = "Verified"
    /\ verifiedTarget = TRUE
    /\ targetVault \in liveKeys
    /\ rowPresent[targetVault] = Secrets
    /\ activeVault' = targetVault
    /\ sourceVault' = targetVault
    /\ targetVault' = "none"
    /\ stage' = "Idle"
    /\ verifiedTarget' = FALSE
    /\ rowPresent' = [v \in Vaults |-> IF v = targetVault THEN Secrets ELSE {}]
    /\ UNCHANGED <<liveKeys, restoredFp, publishedPlaintext>>

RestoreRecovery(fp) ==
    /\ stage = "Idle"
    /\ fp \in {"fp_match", "fp_wrong"}
    /\ IF fp = "fp_match" \/ BugAcceptWrongRecovery
       THEN restoredFp' = fp
       ELSE UNCHANGED restoredFp
    /\ UNCHANGED <<activeVault, sourceVault, targetVault, stage, liveKeys, rowPresent, verifiedTarget, publishedPlaintext>>

PublishHealthSnapshot ==
    /\ IF BugLeakPlaintext
       THEN publishedPlaintext' = TRUE
       ELSE publishedPlaintext' = FALSE
    /\ UNCHANGED <<activeVault, sourceVault, targetVault, stage, liveKeys, rowPresent, verifiedTarget, restoredFp>>

Next ==
    \/ \E dst \in Vaults : StartCopy(dst)
    \/ VerifyCopy
    \/ AbortMigration
    \/ ResetAborted
    \/ FlipAndRetire
    \/ \E fp \in {"fp_match", "fp_wrong"} : RestoreRecovery(fp)
    \/ PublishHealthSnapshot

Spec == Init /\ [][Next]_vars

InvReadableCopyAlwaysExists ==
    \A s \in Secrets : \E v \in liveKeys : s \in rowPresent[v]

InvFailedMigrationKeepsSource ==
    stage = "Aborted" => activeVault = sourceVault

InvRecoveryMatchesFingerprint ==
    restoredFp \in {"none", "fp_match"}

InvNoPlaintextLeak ==
    publishedPlaintext = FALSE

=============================================================================
