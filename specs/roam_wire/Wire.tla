---- MODULE Wire ----
EXTENDS Naturals

\* Formal boundary soundness model for PR-03 Chord Link Wire v6 and BridgeCall codec
\* (`crates/roam-core/src/wire/` and `packages/roam-sdk/src/v1/{wire,bridge}.ts`).
\*
\* Proves:
\*   1. RejectBeforeEffect: malformed, over-bound, or unvalidated frames never cause a dispatch effect.
\*   2. ContractVersionFenced: unsupported protocol (non-v6) or contract versions fail before dispatch.

CONSTANTS
    ALLOW_WRONG_VERSION,
    DISPATCH_BEFORE_VALIDATE

VARIABLES
    step,
    dispatched,
    effects,
    rejected,
    wrong_version_effect,
    invalid_frame_effect

ProtocolVersions == {"pv_v6", "pv_v5", "pv_v7"}
ContractVersions == {"cv_ok", "cv_mismatch"}
FrameShapes == {"valid_chord", "valid_bridge", "corrupt_flags", "over_bound"}

MaxSteps == 2

vars == <<step, dispatched, effects, rejected, wrong_version_effect, invalid_frame_effect>>

VersionOk(pv, cv) == pv = "pv_v6" /\ cv = "cv_ok"
ShapeOk(sh) == sh \in {"valid_chord", "valid_bridge"}

Accepts(pv, cv, sh) ==
    /\ (VersionOk(pv, cv) \/ ALLOW_WRONG_VERSION)
    /\ ShapeOk(sh)

Init ==
    /\ step = 0
    /\ dispatched = 0
    /\ effects = 0
    /\ rejected = 0
    /\ wrong_version_effect = FALSE
    /\ invalid_frame_effect = FALSE

ProcessFrame(pv, cv, sh) ==
    /\ step < MaxSteps
    /\ step' = step + 1
    /\ IF DISPATCH_BEFORE_VALIDATE
       THEN /\ dispatched' = dispatched + 1
            /\ effects' = effects + 1
            /\ rejected' = rejected
            /\ wrong_version_effect' = (wrong_version_effect \/ ~VersionOk(pv, cv))
            /\ invalid_frame_effect' = (invalid_frame_effect \/ ~ShapeOk(sh))
       ELSE IF Accepts(pv, cv, sh)
            THEN /\ dispatched' = dispatched + 1
                 /\ effects' = effects + 1
                 /\ rejected' = rejected
                 /\ wrong_version_effect' = (wrong_version_effect \/ ~VersionOk(pv, cv))
                 /\ invalid_frame_effect' = (invalid_frame_effect \/ ~ShapeOk(sh))
            ELSE /\ dispatched' = dispatched
                 /\ effects' = effects
                 /\ rejected' = rejected + 1
                 /\ UNCHANGED <<wrong_version_effect, invalid_frame_effect>>

Done ==
    /\ step = MaxSteps
    /\ UNCHANGED vars

Next ==
    \/ (\E pv \in ProtocolVersions, cv \in ContractVersions, sh \in FrameShapes :
            ProcessFrame(pv, cv, sh))
    \/ Done

ContractVersionFenced == ~wrong_version_effect

RejectBeforeEffect ==
    /\ ~invalid_frame_effect
    /\ ~wrong_version_effect

DispatchAccounted ==
    /\ dispatched = effects
    /\ dispatched + rejected = step

====
