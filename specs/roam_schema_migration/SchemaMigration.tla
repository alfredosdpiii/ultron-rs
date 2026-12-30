---- MODULE SchemaMigration ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    ALLOW_PARTIAL_PUBLISH,
    ALLOW_FINGERPRINT_DRIFT

Rows == {1, 2, 3}
MaxVersion == 3
MaxSteps == 10

\* Canonical fingerprint of version v is v; drifted fingerprint is v + 10.
CanonicalFp(v) == v
DriftedFp(v) == v + 10

VARIABLES
    step,
    table_version,
    table_state,
    table_fp,
    row_ver,
    max_committed_ver,
    max_row_ver,
    crashed,
    drifted_open_accepted

vars == <<step, table_version, table_state, table_fp, row_ver, max_committed_ver, max_row_ver, crashed, drifted_open_accepted>>

Init ==
    /\ step = 0
    /\ table_version = 1
    /\ table_state = "ready"
    /\ table_fp = CanonicalFp(1)
    /\ row_ver = [r \in Rows |-> 1]
    /\ max_committed_ver = 1
    /\ max_row_ver = [r \in Rows |-> 1]
    /\ crashed = FALSE
    /\ drifted_open_accepted = FALSE

\* Commit (A): begin migrating from ready v to v + 1.
BeginMigration ==
    /\ step < MaxSteps
    /\ ~crashed
    /\ table_state = "ready"
    /\ table_version < MaxVersion
    /\ LET next_v == table_version + 1
       IN /\ step' = step + 1
          /\ table_version' = next_v
          /\ table_state' = "migrating"
          /\ table_fp' = CanonicalFp(next_v)
          /\ max_committed_ver' = IF next_v > max_committed_ver THEN next_v ELSE max_committed_ver
          /\ UNCHANGED <<row_ver, max_row_ver, crashed, drifted_open_accepted>>

\* Chunk commit: migrate a non-empty subset of rows with $v < table_version to table_version.
MigrateChunk ==
    /\ step < MaxSteps
    /\ ~crashed
    /\ table_state = "migrating"
    /\ \E r \in Rows :
        /\ row_ver[r] < table_version
        /\ step' = step + 1
        /\ row_ver' = [row_ver EXCEPT ![r] = table_version]
        /\ max_row_ver' = [max_row_ver EXCEPT ![r] = IF table_version > max_row_ver[r] THEN table_version ELSE max_row_ver[r]]
        /\ UNCHANGED <<table_version, table_state, table_fp, max_committed_ver, crashed, drifted_open_accepted>>

\* Commit (Z): publish ready once all rows are stamped with table_version (unless ALLOW_PARTIAL_PUBLISH injects the bug).
FinishMigration ==
    /\ step < MaxSteps
    /\ ~crashed
    /\ table_state = "migrating"
    /\ (ALLOW_PARTIAL_PUBLISH \/ (\A r \in Rows : row_ver[r] = table_version))
    /\ step' = step + 1
    /\ table_state' = "ready"
    /\ UNCHANGED <<table_version, table_fp, row_ver, max_committed_ver, max_row_ver, crashed, drifted_open_accepted>>

\* Process crash at any step: durable SQLite state survives intact.
Crash ==
    /\ step < MaxSteps
    /\ ~crashed
    /\ step' = step + 1
    /\ crashed' = TRUE
    /\ UNCHANGED <<table_version, table_state, table_fp, row_ver, max_committed_ver, max_row_ver, drifted_open_accepted>>

\* Reopen after crash with matching code history: resumes cleanly without resetting version or rows.
ReopenMatching ==
    /\ step < MaxSteps
    /\ crashed
    /\ table_fp = CanonicalFp(table_version)
    /\ step' = step + 1
    /\ crashed' = FALSE
    /\ UNCHANGED <<table_version, table_state, table_fp, row_ver, max_committed_ver, max_row_ver, drifted_open_accepted>>

\* Attempt to open with a drifted (edited-in-place) schema fingerprint at table_version.
\* Correctly fenced -> refused (state unchanged); broken config accepts it.
OpenWithDriftedFingerprint ==
    /\ step < MaxSteps
    /\ LET code_fp == DriftedFp(table_version)
       IN IF code_fp # table_fp /\ ~ALLOW_FINGERPRINT_DRIFT
          THEN FALSE
          ELSE /\ step' = step + 1
               /\ crashed' = FALSE
               /\ drifted_open_accepted' = TRUE
               /\ UNCHANGED <<table_version, table_state, table_fp, row_ver, max_committed_ver, max_row_ver>>

\* Attempt downgrade with code_version < table_version: always refused (no-op / stays intact).
AttemptDowngrade ==
    /\ step < MaxSteps
    /\ table_version > 1
    /\ step' = step + 1
    /\ UNCHANGED <<table_version, table_state, table_fp, row_ver, max_committed_ver, max_row_ver, crashed, drifted_open_accepted>>

Next ==
    \/ BeginMigration
    \/ MigrateChunk
    \/ FinishMigration
    \/ Crash
    \/ ReopenMatching
    \/ OpenWithDriftedFingerprint
    \/ AttemptDowngrade

AtomicPublication ==
    (table_state = "ready") =>
        (/\ \A r \in Rows : row_ver[r] = table_version
         /\ table_fp = CanonicalFp(table_version))

NoSilentReset ==
    /\ table_version >= max_committed_ver
    /\ \A r \in Rows : row_ver[r] >= max_row_ver[r]
    /\ \A r \in Rows : row_ver[r] <= table_version

FingerprintFenced ==
    ~drifted_open_accepted

====
