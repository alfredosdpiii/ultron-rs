---- MODULE trace_normalization ----
\* Soundness model of the Roam differential parity trace normalizer and redactor
\* (`crates/acceptance/src/roam_oracle.rs`).
\*
\* Proves three invariants across all combinations of secrets, ephemeral fields,
\* roles, HTTP/WS statuses, and denial outcomes:
\*   1. NoSecretLeak    - no raw bearer token, owner-link token, or vault secret survives normalization.
\*   2. DenialPreserved - traces differing in denial outcome, status/close code, or actor role
\*                        never normalize equal.
\*   3. Idempotent      - Normalize(Normalize(t)) = Normalize(t).

CONSTANTS
    REDACT_SECRETS,
    PRESERVE_DENIAL,
    IDEMPOTENT_REDACTION

VARIABLES
    t1,
    t2,
    n1,
    n2,
    n1_twice,
    n2_twice

RawSecrets == {"raw_bearer", "raw_owner_link", "raw_vault"}
SecretValues == RawSecrets \cup {"redacted", "double_redacted", "none"}
Denials == {"allow", "deny_forbidden", "deny_unauthorized"}
Statuses == {"ok_200", "err_403", "ws_4403"}
Roles == {"owner", "guest"}
Ephemerals == {"raw_ephemeral", "normalized"}

Events == [
    secret: RawSecrets \cup {"none"},
    denial: Denials,
    status: Statuses,
    role: Roles,
    ephemeral: Ephemerals
]

NormalizeSecret(s) ==
    IF ~REDACT_SECRETS THEN s
    ELSE IF s \in RawSecrets THEN "redacted"
    ELSE IF s = "redacted" /\ ~IDEMPOTENT_REDACTION THEN "double_redacted"
    ELSE s

NormalizeDenial(d) ==
    IF PRESERVE_DENIAL THEN d ELSE "allow"

NormalizeStatus(st) ==
    IF PRESERVE_DENIAL THEN st ELSE "ok_200"

NormalizeRole(r) ==
    IF PRESERVE_DENIAL THEN r ELSE "owner"

NormalizeEphemeral(ep) ==
    IF ep = "raw_ephemeral" THEN "normalized" ELSE ep

Normalize(e) == [
    secret |-> NormalizeSecret(e.secret),
    denial |-> NormalizeDenial(e.denial),
    status |-> NormalizeStatus(e.status),
    role |-> NormalizeRole(e.role),
    ephemeral |-> NormalizeEphemeral(e.ephemeral)
]

Init ==
    /\ t1 \in Events
    /\ t2 \in Events
    /\ n1 = Normalize(t1)
    /\ n2 = Normalize(t2)
    /\ n1_twice = Normalize(n1)
    /\ n2_twice = Normalize(n2)

Next ==
    UNCHANGED <<t1, t2, n1, n2, n1_twice, n2_twice>>

NoSecretLeak ==
    /\ n1.secret \notin RawSecrets
    /\ n2.secret \notin RawSecrets

DenialPreserved ==
    ((t1.denial # t2.denial) \/ (t1.status # t2.status) \/ (t1.role # t2.role))
        => (n1 # n2)

Idempotent ==
    /\ n1_twice = n1
    /\ n2_twice = n2

====
