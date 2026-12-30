---- MODULE Migrate ----
EXTENDS Naturals

CONSTANTS
    AllowSourceMutation,
    AllowDryRunWrite,
    AllowUnknownSchema,
    DropPreResetOnSwap

VARIABLES
    sourceSchema,
    sourceMutated,
    runMode,
    staging,
    targetState,
    targetMutated,
    preResetRetained,
    rejected

vars == <<sourceSchema, sourceMutated, runMode, staging, targetState, targetMutated, preResetRetained, rejected>>

Schemas == {"pre_reset", "v1", "behind", "unknown"}
RunModes == {"idle", "dry_run", "real"}
StagingStates == {"none", "copied", "converted", "marked"}
TargetStates == {"original", "swapping", "migrated", "rolled_back"}

TypeOK ==
    /\ sourceSchema \in Schemas
    /\ sourceMutated \in BOOLEAN
    /\ runMode \in RunModes
    /\ staging \in StagingStates
    /\ targetState \in TargetStates
    /\ targetMutated \in BOOLEAN
    /\ preResetRetained \in BOOLEAN
    /\ rejected \in BOOLEAN

Init ==
    /\ sourceSchema \in Schemas
    /\ sourceMutated = FALSE
    /\ runMode = "idle"
    /\ staging = "none"
    /\ targetState = "original"
    /\ targetMutated = FALSE
    /\ preResetRetained = FALSE
    /\ rejected = FALSE

StartDryRun ==
    /\ runMode = "idle"
    /\ staging = "none"
    /\ targetState = "original"
    /\ ~rejected
    /\ runMode' = "dry_run"
    /\ UNCHANGED <<sourceSchema, sourceMutated, staging, targetState, targetMutated, preResetRetained, rejected>>

StartRealMigrate ==
    /\ runMode = "idle"
    /\ staging = "none"
    /\ targetState = "original"
    /\ ~rejected
    /\ runMode' = "real"
    /\ UNCHANGED <<sourceSchema, sourceMutated, staging, targetState, targetMutated, preResetRetained, rejected>>

RejectIncompatible ==
    /\ runMode \in {"dry_run", "real"}
    /\ staging = "none"
    /\ sourceSchema \in {"behind", "unknown"}
    /\ ~rejected
    /\ rejected' = TRUE
    /\ runMode' = "idle"
    /\ UNCHANGED <<sourceSchema, sourceMutated, staging, targetState, targetMutated, preResetRetained>>

StageCopy ==
    /\ runMode \in {"dry_run", "real"}
    /\ staging = "none"
    /\ ~rejected
    /\ (sourceSchema = "pre_reset" \/ (AllowUnknownSchema /\ sourceSchema \in {"behind", "unknown"}))
    /\ staging' = "copied"
    /\ sourceMutated' = IF AllowSourceMutation THEN TRUE ELSE sourceMutated
    /\ UNCHANGED <<sourceSchema, runMode, targetState, targetMutated, preResetRetained, rejected>>

ConvertAndValidate ==
    /\ runMode \in {"dry_run", "real"}
    /\ staging = "copied"
    /\ staging' = "converted"
    /\ UNCHANGED <<sourceSchema, sourceMutated, runMode, targetState, targetMutated, preResetRetained, rejected>>

FinishDryRun ==
    /\ runMode = "dry_run"
    /\ staging = "converted"
    /\ staging' = "none"
    /\ runMode' = "idle"
    /\ targetMutated' = IF AllowDryRunWrite THEN TRUE ELSE targetMutated
    /\ UNCHANGED <<sourceSchema, sourceMutated, targetState, preResetRetained, rejected>>

MarkComplete ==
    /\ runMode = "real"
    /\ staging = "converted"
    /\ staging' = "marked"
    /\ UNCHANGED <<sourceSchema, sourceMutated, runMode, targetState, targetMutated, preResetRetained, rejected>>

BeginSwap ==
    /\ runMode = "real"
    /\ staging = "marked"
    /\ targetState = "original"
    /\ targetState' = "swapping"
    /\ preResetRetained' = IF DropPreResetOnSwap THEN FALSE ELSE TRUE
    /\ UNCHANGED <<sourceSchema, sourceMutated, runMode, staging, targetMutated, rejected>>

CompleteSwap ==
    /\ runMode = "real"
    /\ staging = "marked"
    /\ targetState = "swapping"
    /\ targetState' = "migrated"
    /\ targetMutated' = TRUE
    /\ staging' = "none"
    /\ runMode' = "idle"
    /\ UNCHANGED <<sourceSchema, sourceMutated, preResetRetained, rejected>>

SwapFailRollback ==
    /\ runMode = "real"
    /\ staging = "marked"
    /\ targetState = "swapping"
    /\ targetState' = "rolled_back"
    /\ preResetRetained' = FALSE
    /\ staging' = "none"
    /\ runMode' = "idle"
    /\ UNCHANGED <<sourceSchema, sourceMutated, targetMutated, rejected>>

AlreadyV1Noop ==
    /\ runMode \in {"dry_run", "real"}
    /\ staging = "none"
    /\ sourceSchema = "v1"
    /\ runMode' = "idle"
    /\ UNCHANGED <<sourceSchema, sourceMutated, staging, targetState, targetMutated, preResetRetained, rejected>>

Next ==
    \/ StartDryRun
    \/ StartRealMigrate
    \/ RejectIncompatible
    \/ StageCopy
    \/ ConvertAndValidate
    \/ FinishDryRun
    \/ MarkComplete
    \/ BeginSwap
    \/ CompleteSwap
    \/ SwapFailRollback
    \/ AlreadyV1Noop

Spec == Init /\ [][Next]_vars

InvSourceNeverMutated ==
    ~sourceMutated

InvDryRunZeroWrites ==
    (targetState = "original") => ~targetMutated

InvUnknownSchemaRejected ==
    (sourceSchema \in {"behind", "unknown"}) => (staging = "none" /\ targetState = "original")

InvPreResetRetainedOnSwap ==
    (targetState = "migrated") => preResetRetained

====
