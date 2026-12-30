---- MODULE id_wire ----
EXTENDS Naturals

\* Soundness model of the Roam branded ID and raw wire envelope boundary validator
\* (`crates/roam-core/src/id.rs` and `crates/roam-core/src/wire_fixture.rs`).
\*
\* Proves RejectBeforeEffect: invalid IDs, unsupported protocol versions,
\* bad frame lengths, and unknown wire tags are rejected at the boundary
\* before any dispatched state mutation or effect occurs.

CONSTANTS
    REJECT_BAD_ID,
    REJECT_UNKNOWN_TAG,
    REJECT_BAD_VERSION,
    REJECT_BAD_LENGTH

VARIABLES
    step,
    dispatched,
    effects,
    rejected,
    bad_id_effect,
    unknown_tag_effect,
    bad_version_effect,
    bad_length_effect

IdClasses == {"id_ok", "id_empty", "id_reserved", "id_traversal", "id_control", "id_prefix"}
VersionClasses == {"ver_ok", "ver_mismatch"}
TagClasses == {"tag_chord", "tag_durable", "tag_server", "tag_unknown"}
LengthClasses == {"len_ok", "len_mismatch", "len_oversized"}

MaxSteps == 2

vars == <<step, dispatched, effects, rejected, bad_id_effect, unknown_tag_effect, bad_version_effect, bad_length_effect>>

Accepts(id_c, ver_c, tag_c, len_c) ==
    /\ (id_c = "id_ok" \/ ~REJECT_BAD_ID)
    /\ (ver_c = "ver_ok" \/ ~REJECT_BAD_VERSION)
    /\ (tag_c /= "tag_unknown" \/ ~REJECT_UNKNOWN_TAG)
    /\ (len_c = "len_ok" \/ ~REJECT_BAD_LENGTH)

Init ==
    /\ step = 0
    /\ dispatched = 0
    /\ effects = 0
    /\ rejected = 0
    /\ bad_id_effect = FALSE
    /\ unknown_tag_effect = FALSE
    /\ bad_version_effect = FALSE
    /\ bad_length_effect = FALSE

ProcessFrame(id_c, ver_c, tag_c, len_c) ==
    /\ step < MaxSteps
    /\ step' = step + 1
    /\ IF Accepts(id_c, ver_c, tag_c, len_c)
       THEN /\ dispatched' = dispatched + 1
            /\ effects' = effects + 1
            /\ rejected' = rejected
            /\ bad_id_effect' = (bad_id_effect \/ (id_c /= "id_ok"))
            /\ unknown_tag_effect' = (unknown_tag_effect \/ (tag_c = "tag_unknown"))
            /\ bad_version_effect' = (bad_version_effect \/ (ver_c /= "ver_ok"))
            /\ bad_length_effect' = (bad_length_effect \/ (len_c /= "len_ok"))
       ELSE /\ dispatched' = dispatched
            /\ effects' = effects
            /\ rejected' = rejected + 1
            /\ UNCHANGED <<bad_id_effect, unknown_tag_effect, bad_version_effect, bad_length_effect>>

Done ==
    /\ step = MaxSteps
    /\ UNCHANGED vars

Next ==
    \/ (\E id_c \in IdClasses, ver_c \in VersionClasses, tag_c \in TagClasses, len_c \in LengthClasses :
            ProcessFrame(id_c, ver_c, tag_c, len_c))
    \/ Done

NoBadIdEffect == ~bad_id_effect
NoUnknownTagEffect == ~unknown_tag_effect
RejectBeforeEffect ==
    /\ ~bad_id_effect
    /\ ~unknown_tag_effect
    /\ ~bad_version_effect
    /\ ~bad_length_effect
DispatchMatchesEffects ==
    /\ dispatched = effects
    /\ dispatched + rejected = step

====
