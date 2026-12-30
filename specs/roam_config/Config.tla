---- MODULE Config ----
\* Formal model of Ultron Roam PR-06 layered configuration delivery:
\*   - Monotonic revision publishing & owner ACK tracking (`MonotoneAck`)
\*   - Symlink-ancestor trust gating on device policy (`TrustedDeviceOnly`)
\*   - Device policy dominance over user layer, including held prior policy (`PolicyDominance`)
EXTENDS Naturals, FiniteSets

CONSTANTS
  Owners,                 \* e.g. {"base", "plugins"}
  Values,                 \* e.g. {"v1", "v2"}
  MaxRev,                 \* e.g. 3
  SAFE_POLICY_DOMINANCE,  \* TRUE: device policy dominates user layer; FALSE allows user bypass
  SAFE_TRUST_GATE,        \* TRUE: untrusted device policy is never applied (holds prior trusted value)
  SAFE_STALE_ACK_REJECT   \* TRUE: ACKs for stale revisions are rejected and check requires current rev

VARIABLES
  revision,               \* monotonic published revision in 0..MaxRev
  policyTrusted,          \* BOOLEAN: whether device policy ancestor walk currently passes
  policyDisk,             \* "none" \cup Values: value currently on disk under device policy
  userDisk,               \* "none" \cup Values: value currently on disk under user config
  heldPolicy,             \* "none" \cup Values: last trusted device policy value held across errors
  effectiveVal,           \* "none" \cup Values: effective published value for the key
  effectiveFromUntrusted, \* BOOLEAN: TRUE if an untrusted policy value was ever applied
  ownerAckRev,            \* [Owners -> 0..MaxRev]: last accepted ACK revision per owner
  ownerAckOk,             \* [Owners -> BOOLEAN]: last accepted ACK health per owner
  checkPassedRev,         \* 0..MaxRev: revision for which `config check` last returned ok=TRUE
  ackDecreased            \* BOOLEAN: TRUE if an owner ACK revision ever moved backwards

vars == <<
  revision, policyTrusted, policyDisk, userDisk, heldPolicy,
  effectiveVal, effectiveFromUntrusted, ownerAckRev, ownerAckOk,
  checkPassedRev, ackDecreased
>>

NoneOrVal == {"none"} \cup Values

ActivePolicy ==
  IF policyTrusted /\ policyDisk # "none" THEN policyDisk
  ELSE IF ~policyTrusted THEN heldPolicy
  ELSE "none"

ComputeEffective(pol, usr) ==
  IF SAFE_POLICY_DOMINANCE THEN
    IF pol # "none" THEN pol ELSE usr
  ELSE
    IF usr # "none" THEN usr ELSE pol

Init ==
  /\ revision = 0
  /\ policyTrusted = TRUE
  /\ policyDisk = "none"
  /\ userDisk = "none"
  /\ heldPolicy = "none"
  /\ effectiveVal = "none"
  /\ effectiveFromUntrusted = FALSE
  /\ ownerAckRev = [o \in Owners |-> 0]
  /\ ownerAckOk = [o \in Owners |-> FALSE]
  /\ checkPassedRev = 0
  /\ ackDecreased = FALSE

\* Mutate user config on disk and reconcile a new monotonic revision.
WriteUser(v) ==
  /\ v \in NoneOrVal
  /\ v # userDisk
  /\ revision < MaxRev
  /\ userDisk' = v
  /\ revision' = revision + 1
  /\ effectiveVal' = ComputeEffective(ActivePolicy, v)
  /\ UNCHANGED <<policyTrusted, policyDisk, heldPolicy, effectiveFromUntrusted, ownerAckRev, ownerAckOk, checkPassedRev, ackDecreased>>

\* Mutate trusted device policy on disk (or delete it) and reconcile.
WriteTrustedPolicy(v) ==
  /\ v \in NoneOrVal
  /\ revision < MaxRev
  /\ policyTrusted' = TRUE
  /\ policyDisk' = v
  /\ heldPolicy' = v
  /\ revision' = revision + 1
  /\ effectiveVal' = ComputeEffective(v, userDisk)
  /\ UNCHANGED <<userDisk, effectiveFromUntrusted, ownerAckRev, ownerAckOk, checkPassedRev, ackDecreased>>

\* Introduce an untrusted symlink ancestor under device policy with attacker value `v`.
WriteUntrustedPolicy(v) ==
  /\ v \in Values
  /\ revision < MaxRev
  /\ policyTrusted' = FALSE
  /\ policyDisk' = v
  /\ revision' = revision + 1
  /\ IF SAFE_TRUST_GATE THEN
       /\ effectiveVal' = ComputeEffective(heldPolicy, userDisk)
       /\ effectiveFromUntrusted' = effectiveFromUntrusted
     ELSE
       /\ effectiveVal' = v
       /\ effectiveFromUntrusted' = TRUE
  /\ UNCHANGED <<userDisk, heldPolicy, ownerAckRev, ownerAckOk, checkPassedRev, ackDecreased>>

\* Owner submits an acknowledgment for revision `r` (possibly stale `r < revision`).
SubmitAck(o, r, ok) ==
  /\ o \in Owners
  /\ r \in 1..revision
  /\ ok \in BOOLEAN
  /\ IF SAFE_STALE_ACK_REJECT THEN
       /\ r = revision
       /\ ownerAckRev[o] < revision
       /\ ownerAckRev' = [ownerAckRev EXCEPT ![o] = r]
       /\ ownerAckOk' = [ownerAckOk EXCEPT ![o] = ok]
       /\ ackDecreased' = (ackDecreased \/ r < ownerAckRev[o])
     ELSE
       \* Broken mode: accepts stale ACKs from older revisions!
       /\ ownerAckRev' = [ownerAckRev EXCEPT ![o] = r]
       /\ ownerAckOk' = [ownerAckOk EXCEPT ![o] = ok]
       /\ ackDecreased' = (ackDecreased \/ r < ownerAckRev[o])
  /\ UNCHANGED <<revision, policyTrusted, policyDisk, userDisk, heldPolicy, effectiveVal, effectiveFromUntrusted, checkPassedRev>>

\* `config check` passes only when trust holds and all owners have ACKed ok.
ConfigCheckPass ==
  /\ revision > 0
  /\ policyTrusted
  /\ IF SAFE_STALE_ACK_REJECT THEN
       \A o \in Owners : ownerAckRev[o] = revision /\ ownerAckOk[o]
     ELSE
       \A o \in Owners : ownerAckRev[o] > 0 /\ ownerAckOk[o]
  /\ checkPassedRev' = revision
  /\ UNCHANGED <<revision, policyTrusted, policyDisk, userDisk, heldPolicy, effectiveVal, effectiveFromUntrusted, ownerAckRev, ownerAckOk, ackDecreased>>

Next ==
  \/ \E v \in NoneOrVal : WriteUser(v)
  \/ \E v \in NoneOrVal : WriteTrustedPolicy(v)
  \/ \E v \in Values : WriteUntrustedPolicy(v)
  \/ \E o \in Owners, r \in 1..MaxRev, ok \in BOOLEAN : SubmitAck(o, r, ok)
  \/ ConfigCheckPass

Spec == Init /\ [][Next]_vars

\* Invariant 1: Whenever trusted or held device policy sets a value, it dominates the user layer.
PolicyDominance ==
  ActivePolicy # "none" => effectiveVal = ActivePolicy

\* Invariant 2: Untrusted device policy values are never applied to effective configuration.
TrustedDeviceOnly ==
  ~effectiveFromUntrusted

\* Invariant 3: Owner ACKs are monotone, never exceed revision, and check only passes once every
\* owner has ACKed the current revision with ok=TRUE.
MonotoneAck ==
  /\ ~ackDecreased
  /\ \A o \in Owners : ownerAckRev[o] <= revision
  /\ (checkPassedRev = revision /\ revision > 0) =>
       \A o \in Owners : ownerAckRev[o] = revision /\ ownerAckOk[o]
====
