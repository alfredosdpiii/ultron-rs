---- MODULE GitReview ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Principals,
    Comments,
    MaxCommits,
    MaxLineVersion,
    ALLOW_UNAUTH_READ,
    ALLOW_INACCURATE_ANCHOR,
    ALLOW_UNORDERED_STACK,
    ALLOW_STALE_AS_CURRENT

VARIABLES
    read_grants,
    stack,
    next_commit,
    line_version,
    inspections,
    comment_exists,
    comment_version,
    comment_status,
    handoff_count

vars == <<
    read_grants,
    stack,
    next_commit,
    line_version,
    inspections,
    comment_exists,
    comment_version,
    comment_status,
    handoff_count
>>

Init ==
    /\ read_grants = [p \in Principals |-> FALSE]
    /\ stack = << >>
    /\ next_commit = 1
    /\ line_version = 1
    /\ inspections = << >>
    /\ comment_exists = [c \in Comments |-> FALSE]
    /\ comment_version = [c \in Comments |-> 0]
    /\ comment_status = [c \in Comments |-> "none"]
    /\ handoff_count = [c \in Comments |-> 0]

GrantRead(p) ==
    /\ read_grants[p] = FALSE
    /\ read_grants' = [read_grants EXCEPT ![p] = TRUE]
    /\ UNCHANGED <<stack, next_commit, line_version, inspections, comment_exists, comment_version, comment_status, handoff_count>>

RevokeRead(p) ==
    /\ read_grants[p] = TRUE
    /\ read_grants' = [read_grants EXCEPT ![p] = FALSE]
    /\ UNCHANGED <<stack, next_commit, line_version, inspections, comment_exists, comment_version, comment_status, handoff_count>>

InspectRepo(p) ==
    /\ Len(inspections) < 3
    /\ (read_grants[p] \/ ALLOW_UNAUTH_READ)
    /\ inspections' = Append(inspections, read_grants[p])
    /\ UNCHANGED <<read_grants, stack, next_commit, line_version, comment_exists, comment_version, comment_status, handoff_count>>

PushCommit ==
    /\ Len(stack) < MaxCommits
    /\ next_commit <= MaxCommits
    /\ stack' = Append(stack, next_commit)
    /\ next_commit' = next_commit + 1
    /\ UNCHANGED <<read_grants, line_version, inspections, comment_exists, comment_version, comment_status, handoff_count>>

PushUnorderedCommit ==
    /\ ALLOW_UNORDERED_STACK
    /\ Len(stack) >= 1
    /\ Len(stack) < MaxCommits
    /\ stack' = Append(stack, 0)
    /\ UNCHANGED <<read_grants, next_commit, line_version, inspections, comment_exists, comment_version, comment_status, handoff_count>>

CreateComment(p, c) ==
    /\ comment_exists[c] = FALSE
    /\ (read_grants[p] \/ ALLOW_UNAUTH_READ)
    /\ Len(inspections) < 3
    /\ inspections' = Append(inspections, read_grants[p])
    /\ comment_exists' = [comment_exists EXCEPT ![c] = TRUE]
    /\ comment_version' = [comment_version EXCEPT ![c] = line_version]
    /\ comment_status' = [comment_status EXCEPT ![c] = "current"]
    /\ UNCHANGED <<read_grants, stack, next_commit, line_version, handoff_count>>

EditTargetLine ==
    /\ line_version < MaxLineVersion
    /\ line_version' = line_version + 1
    /\ comment_status' = [c \in Comments |->
            IF ~comment_exists[c] THEN "none"
            ELSE IF comment_version[c] = line_version + 1 THEN "current"
            ELSE IF ALLOW_STALE_AS_CURRENT THEN "current"
            ELSE "outdated"
       ]
    /\ UNCHANGED <<read_grants, stack, next_commit, inspections, comment_exists, comment_version, handoff_count>>

CorruptFreshAnchor(c) ==
    /\ ALLOW_INACCURATE_ANCHOR
    /\ comment_exists[c]
    /\ comment_version[c] = line_version
    /\ comment_status[c] = "current"
    /\ comment_status' = [comment_status EXCEPT ![c] = "outdated"]
    /\ UNCHANGED <<read_grants, stack, next_commit, line_version, inspections, comment_exists, comment_version, handoff_count>>

HandoffComment(p, c) ==
    /\ comment_exists[c]
    /\ read_grants[p]
    /\ handoff_count[c] = 0
    /\ handoff_count' = [handoff_count EXCEPT ![c] = 1]
    /\ UNCHANGED <<read_grants, stack, next_commit, line_version, inspections, comment_exists, comment_version, comment_status>>

Next ==
    \/ \E p \in Principals : GrantRead(p)
    \/ \E p \in Principals : RevokeRead(p)
    \/ \E p \in Principals : InspectRepo(p)
    \/ PushCommit
    \/ PushUnorderedCommit
    \/ \E p \in Principals, c \in Comments : CreateComment(p, c)
    \/ EditTargetLine
    \/ \E c \in Comments : CorruptFreshAnchor(c)
    \/ \E p \in Principals, c \in Comments : HandoffComment(p, c)

Spec == Init /\ [][Next]_vars

InvReadGrantRequired ==
    \A i \in 1..Len(inspections) : inspections[i] = TRUE

InvAnchorStateAccurate ==
    \A c \in Comments :
        (comment_exists[c] /\ comment_version[c] = line_version) => comment_status[c] = "current"

InvCommitStackOrdered ==
    \A i \in 1..Len(stack) :
        \A j \in 1..Len(stack) :
            (i < j) => (stack[i] < stack[j])

InvNoStaleCommentAsCurrent ==
    \A c \in Comments :
        (comment_exists[c] /\ comment_version[c] # line_version) => comment_status[c] # "current"

====
