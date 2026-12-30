---- MODULE Transfers ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    Leases,
    Paths,
    ProtectedPaths,
    Uploads,
    MaxFileSize,
    MaxRangeChunk,
    EXPOSE_PARTIAL_UPLOAD,
    ALLOW_UNBOUNDED_RANGE,
    ALLOW_POST_REVOKE_STREAM,
    EXPOSE_PROTECTED_PATH

VARIABLES
    leaseLive,
    leaseHasWork,
    stagingUploads,
    visibleFiles,
    exposedPaths,
    streamActive,
    emittedAfterRevoke,
    rangeReadViolation

vars == <<
    leaseLive,
    leaseHasWork,
    stagingUploads,
    visibleFiles,
    exposedPaths,
    streamActive,
    emittedAfterRevoke,
    rangeReadViolation
>>

AllowedPaths == Paths \ ProtectedPaths

Init ==
    /\ leaseLive = [l \in Leases |-> FALSE]
    /\ leaseHasWork = [l \in Leases |-> FALSE]
    /\ stagingUploads = [u \in Uploads |-> [active |-> FALSE, lease |-> CHOOSE l \in Leases : TRUE, path |-> CHOOSE p \in Paths : TRUE, complete |-> FALSE]]
    /\ visibleFiles = {}
    /\ exposedPaths = {}
    /\ streamActive = [l \in Leases |-> FALSE]
    /\ emittedAfterRevoke = FALSE
    /\ rangeReadViolation = FALSE

GrantLease(l, hasWork) ==
    /\ l \in Leases
    /\ ~leaseLive[l]
    /\ hasWork \in BOOLEAN
    /\ leaseLive' = [leaseLive EXCEPT ![l] = TRUE]
    /\ leaseHasWork' = [leaseHasWork EXCEPT ![l] = hasWork]
    /\ UNCHANGED <<stagingUploads, visibleFiles, exposedPaths, streamActive, emittedAfterRevoke, rangeReadViolation>>

RevokeLease(l) ==
    /\ l \in Leases
    /\ leaseLive[l]
    /\ leaseLive' = [leaseLive EXCEPT ![l] = FALSE]
    /\ streamActive' =
        IF ALLOW_POST_REVOKE_STREAM
        THEN streamActive
        ELSE [streamActive EXCEPT ![l] = FALSE]
    /\ UNCHANGED <<leaseHasWork, stagingUploads, visibleFiles, exposedPaths, emittedAfterRevoke, rangeReadViolation>>

StartStream(l, p) ==
    /\ l \in Leases
    /\ p \in Paths
    /\ leaseLive[l]
    /\ leaseHasWork[l]
    /\ ~streamActive[l]
    /\ \/ p \notin ProtectedPaths
       \/ EXPOSE_PROTECTED_PATH
    /\ streamActive' = [streamActive EXCEPT ![l] = TRUE]
    /\ exposedPaths' = exposedPaths \cup {p}
    /\ UNCHANGED <<leaseLive, leaseHasWork, stagingUploads, visibleFiles, emittedAfterRevoke, rangeReadViolation>>

EmitRangeSlice(l, sliceLen) ==
    /\ l \in Leases
    /\ streamActive[l]
    /\ sliceLen \in 1..(MaxRangeChunk + 1)
    /\ \/ (sliceLen <= MaxRangeChunk /\ sliceLen <= MaxFileSize)
       \/ ALLOW_UNBOUNDED_RANGE
    /\ \/ (leaseLive[l] /\ leaseHasWork[l])
       \/ ALLOW_POST_REVOKE_STREAM
    /\ rangeReadViolation' =
        IF sliceLen > MaxRangeChunk \/ sliceLen > MaxFileSize
        THEN TRUE
        ELSE rangeReadViolation
    /\ emittedAfterRevoke' =
        IF ~leaseLive[l] \/ ~leaseHasWork[l]
        THEN TRUE
        ELSE emittedAfterRevoke
    /\ UNCHANGED <<leaseLive, leaseHasWork, stagingUploads, visibleFiles, exposedPaths, streamActive>>

EndStream(l) ==
    /\ l \in Leases
    /\ streamActive[l]
    /\ streamActive' = [streamActive EXCEPT ![l] = FALSE]
    /\ UNCHANGED <<leaseLive, leaseHasWork, stagingUploads, visibleFiles, exposedPaths, emittedAfterRevoke, rangeReadViolation>>

StartUpload(u, l, p) ==
    /\ u \in Uploads
    /\ l \in Leases
    /\ p \in Paths
    /\ ~stagingUploads[u].active
    /\ leaseLive[l]
    /\ leaseHasWork[l]
    /\ \/ p \notin ProtectedPaths
       \/ EXPOSE_PROTECTED_PATH
    /\ stagingUploads' = [stagingUploads EXCEPT ![u] = [active |-> TRUE, lease |-> l, path |-> p, complete |-> FALSE]]
    /\ visibleFiles' =
        IF EXPOSE_PARTIAL_UPLOAD
        THEN visibleFiles \cup {[upload |-> u, path |-> p, complete |-> FALSE]}
        ELSE visibleFiles
    /\ exposedPaths' = exposedPaths \cup {p}
    /\ UNCHANGED <<leaseLive, leaseHasWork, streamActive, emittedAfterRevoke, rangeReadViolation>>

FinalizeUpload(u) ==
    /\ u \in Uploads
    /\ stagingUploads[u].active
    /\ leaseLive[stagingUploads[u].lease]
    /\ leaseHasWork[stagingUploads[u].lease]
    /\ LET p == stagingUploads[u].path IN
       /\ stagingUploads' = [stagingUploads EXCEPT ![u].active = FALSE, ![u].complete = TRUE]
       /\ visibleFiles' = (visibleFiles \ {[upload |-> u, path |-> p, complete |-> FALSE]})
                          \cup {[upload |-> u, path |-> p, complete |-> TRUE]}
    /\ UNCHANGED <<leaseLive, leaseHasWork, exposedPaths, streamActive, emittedAfterRevoke, rangeReadViolation>>

CancelUpload(u) ==
    /\ u \in Uploads
    /\ stagingUploads[u].active
    /\ stagingUploads' = [stagingUploads EXCEPT ![u].active = FALSE, ![u].complete = FALSE]
    /\ UNCHANGED <<leaseLive, leaseHasWork, visibleFiles, exposedPaths, streamActive, emittedAfterRevoke, rangeReadViolation>>

Next ==
    \/ \E l \in Leases, hw \in BOOLEAN : GrantLease(l, hw)
    \/ \E l \in Leases : RevokeLease(l)
    \/ \E l \in Leases, p \in Paths : StartStream(l, p)
    \/ \E l \in Leases, s \in 1..(MaxRangeChunk + 1) : EmitRangeSlice(l, s)
    \/ \E l \in Leases : EndStream(l)
    \/ \E u \in Uploads, l \in Leases, p \in Paths : StartUpload(u, l, p)
    \/ \E u \in Uploads : FinalizeUpload(u)
    \/ \E u \in Uploads : CancelUpload(u)

Spec == Init /\ [][Next]_vars

InvNoPartialUploadVisible ==
    \A f \in visibleFiles : f.complete = TRUE

InvBoundedRangeRead ==
    ~rangeReadViolation

InvRevokeStopsStream ==
    /\ ~emittedAfterRevoke
    /\ \A l \in Leases : streamActive[l] => (leaseLive[l] /\ leaseHasWork[l])

InvProtectedHidden ==
    /\ (exposedPaths \cap ProtectedPaths) = {}
    /\ \A f \in visibleFiles : f.path \notin ProtectedPaths

====
