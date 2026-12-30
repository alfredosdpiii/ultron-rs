------------------------------ MODULE Release ------------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
  Versions,
  Artifacts,
  Surfaces,
  AllowMissingChecksumBug,
  AllowBrokenRollbackBug,
  AllowCheckoutLeakBug,
  AllowUnverifiedSignoffBug

VARIABLES
  installed,
  activeVer,
  activeDigests,
  manifestDigests,
  snapshotPresent,
  snapshotVer,
  snapshotDigests,
  rolledBack,
  assetOrigin,
  verifiedSurfaces,
  signedOff

vars == <<
  installed,
  activeVer,
  activeDigests,
  manifestDigests,
  snapshotPresent,
  snapshotVer,
  snapshotDigests,
  rolledBack,
  assetOrigin,
  verifiedSurfaces,
  signedOff
>>

NoDigest == <<"none", "none">>
MissingDigest == <<"missing", "missing">>
DigestFor(v, a) == <<v, a>>
FullManifest(v) == [a \in Artifacts |-> DigestFor(v, a)]

Init ==
  /\ installed = FALSE
  /\ activeVer = "none"
  /\ activeDigests = [a \in Artifacts |-> NoDigest]
  /\ manifestDigests = [a \in Artifacts |-> NoDigest]
  /\ snapshotPresent = FALSE
  /\ snapshotVer = "none"
  /\ snapshotDigests = [a \in Artifacts |-> NoDigest]
  /\ rolledBack = FALSE
  /\ assetOrigin = "none"
  /\ verifiedSurfaces = {}
  /\ signedOff = FALSE

Install(v) ==
  /\ ~installed
  /\ v \in Versions
  /\ installed' = TRUE
  /\ activeVer' = v
  /\ activeDigests' = FullManifest(v)
  /\ IF AllowMissingChecksumBug
       THEN \E a \in Artifacts :
              manifestDigests' = [FullManifest(v) EXCEPT ![a] = MissingDigest]
       ELSE manifestDigests' = FullManifest(v)
  /\ snapshotPresent' = FALSE
  /\ snapshotVer' = "none"
  /\ snapshotDigests' = [a \in Artifacts |-> NoDigest]
  /\ rolledBack' = FALSE
  /\ assetOrigin' = IF AllowCheckoutLeakBug THEN "checkout" ELSE "prefix"
  /\ UNCHANGED <<verifiedSurfaces, signedOff>>

Upgrade(v) ==
  /\ installed
  /\ v \in Versions
  /\ v /= activeVer
  /\ snapshotPresent' = TRUE
  /\ snapshotVer' = activeVer
  /\ snapshotDigests' = activeDigests
  /\ activeVer' = v
  /\ activeDigests' = FullManifest(v)
  /\ manifestDigests' = FullManifest(v)
  /\ rolledBack' = FALSE
  /\ assetOrigin' = IF AllowCheckoutLeakBug THEN "checkout" ELSE "prefix"
  /\ UNCHANGED <<installed, verifiedSurfaces, signedOff>>

Rollback ==
  /\ installed
  /\ snapshotPresent
  /\ ~rolledBack
  /\ IF AllowBrokenRollbackBug
       THEN /\ activeVer' = snapshotVer
            /\ activeDigests' = activeDigests
            /\ manifestDigests' = activeDigests
       ELSE /\ activeVer' = snapshotVer
            /\ activeDigests' = snapshotDigests
            /\ manifestDigests' = snapshotDigests
  /\ rolledBack' = TRUE
  /\ UNCHANGED <<installed, snapshotPresent, snapshotVer, snapshotDigests, assetOrigin, verifiedSurfaces, signedOff>>

VerifySurface(s) ==
  /\ s \in Surfaces
  /\ s \notin verifiedSurfaces
  /\ verifiedSurfaces' = verifiedSurfaces \union {s}
  /\ UNCHANGED <<installed, activeVer, activeDigests, manifestDigests, snapshotPresent, snapshotVer, snapshotDigests, rolledBack, assetOrigin, signedOff>>

SignOff ==
  /\ ~signedOff
  /\ installed
  /\ IF AllowUnverifiedSignoffBug
       THEN TRUE
       ELSE verifiedSurfaces = Surfaces
  /\ signedOff' = TRUE
  /\ UNCHANGED <<installed, activeVer, activeDigests, manifestDigests, snapshotPresent, snapshotVer, snapshotDigests, rolledBack, assetOrigin, verifiedSurfaces>>

Next ==
  \/ \E v \in Versions : Install(v)
  \/ \E v \in Versions : Upgrade(v)
  \/ Rollback
  \/ \E s \in Surfaces : VerifySurface(s)
  \/ SignOff

Spec == Init /\ [][Next]_vars

InvManifestChecksumsComplete ==
  installed => \A a \in Artifacts :
    manifestDigests[a] /= MissingDigest /\ manifestDigests[a] = activeDigests[a]

InvRollbackRestoresPrevious ==
  (installed /\ rolledBack) =>
    (activeVer = snapshotVer /\ activeDigests = snapshotDigests)

InvCleanInstallSelfContained ==
  installed => assetOrigin = "prefix"

InvLedgerZeroUnverifiedGaps ==
  signedOff => verifiedSurfaces = Surfaces

=============================================================================
