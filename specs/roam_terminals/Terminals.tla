--------------------------- MODULE Terminals ---------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Principals,
    ALLOW_INVALID_TICKET_ATTACH,
    ALLOW_UNGRANTED_WRITE,
    ALLOW_NONMONOTONIC_SEQ,
    ALLOW_CLOSE_LEAK_PTY

VARIABLES
    ptyState,           \* "running" | "exited" | "closed"
    ptyAlive,           \* BOOLEAN: OS PTY process is alive
    seq,                \* Nat: monotonic scrollback sequence counter
    lastPublishedSeq,   \* Nat: last published scrollback sequence
    writeGrants,        \* SUBSET Principals
    ticketState,        \* [Principals -> {"none", "valid", "expired", "used", "revoked"}]
    attached,           \* SUBSET Principals
    invalidAttached,    \* BOOLEAN: an attach occurred with a non-valid ticket
    ungrantedWrite,     \* BOOLEAN: a write occurred without a write grant
    seqRegressed        \* BOOLEAN: scrollback sequence decreased or duplicated

vars == <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants, ticketState,
          attached, invalidAttached, ungrantedWrite, seqRegressed>>

Init ==
    /\ ptyState = "running"
    /\ ptyAlive = TRUE
    /\ seq = 0
    /\ lastPublishedSeq = 0
    /\ writeGrants = {}
    /\ ticketState = [p \in Principals |-> "none"]
    /\ attached = {}
    /\ invalidAttached = FALSE
    /\ ungrantedWrite = FALSE
    /\ seqRegressed = FALSE

IssueTicket(p) ==
    /\ ptyState = "running"
    /\ ticketState[p] # "valid"
    /\ ticketState' = [ticketState EXCEPT ![p] = "valid"]
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   attached, invalidAttached, ungrantedWrite, seqRegressed>>

ExpireTicket(p) ==
    /\ ticketState[p] = "valid"
    /\ ticketState' = [ticketState EXCEPT ![p] = "expired"]
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   attached, invalidAttached, ungrantedWrite, seqRegressed>>

AttachValid(p) ==
    /\ ptyState = "running"
    /\ ticketState[p] = "valid"
    /\ ticketState' = [ticketState EXCEPT ![p] = "used"]
    /\ attached' = attached \cup {p}
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   invalidAttached, ungrantedWrite, seqRegressed>>

AttachInvalid(p) ==
    /\ ALLOW_INVALID_TICKET_ATTACH
    /\ ptyState = "running"
    /\ ticketState[p] \in {"none", "expired", "used", "revoked"}
    /\ attached' = attached \cup {p}
    /\ invalidAttached' = TRUE
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   ticketState, ungrantedWrite, seqRegressed>>

GrantWrite(p) ==
    /\ ptyState = "running"
    /\ writeGrants' = writeGrants \cup {p}
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, ticketState,
                   attached, invalidAttached, ungrantedWrite, seqRegressed>>

RevokeViewer(p) ==
    /\ p \in (writeGrants \cup attached)
    /\ writeGrants' = writeGrants \ {p}
    /\ attached' = attached \ {p}
    /\ ticketState' = [ticketState EXCEPT ![p] = "revoked"]
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq,
                   invalidAttached, ungrantedWrite, seqRegressed>>

WriteGranted(p) ==
    /\ ptyState = "running"
    /\ p \in writeGrants
    /\ UNCHANGED vars

WriteUngranted(p) ==
    /\ ALLOW_UNGRANTED_WRITE
    /\ ptyState = "running"
    /\ p \notin writeGrants
    /\ ungrantedWrite' = TRUE
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   ticketState, attached, invalidAttached, seqRegressed>>

EmitOutput ==
    /\ ptyState = "running"
    /\ seq < 3
    /\ lastPublishedSeq' = seq
    /\ seq' = seq + 1
    /\ UNCHANGED <<ptyState, ptyAlive, writeGrants, ticketState,
                   attached, invalidAttached, ungrantedWrite, seqRegressed>>

EmitRegressedOutput ==
    /\ ALLOW_NONMONOTONIC_SEQ
    /\ ptyState = "running"
    /\ seq > 0
    /\ lastPublishedSeq' = seq
    /\ seq' = seq
    /\ seqRegressed' = TRUE
    /\ UNCHANGED <<ptyState, ptyAlive, writeGrants, ticketState,
                   attached, invalidAttached, ungrantedWrite>>

ServerRestart ==
    /\ ptyState = "running"
    /\ attached' = {}
    /\ UNCHANGED <<ptyState, ptyAlive, seq, lastPublishedSeq, writeGrants,
                   ticketState, invalidAttached, ungrantedWrite, seqRegressed>>

ExplicitClose ==
    /\ ptyState # "closed"
    /\ ptyState' = "closed"
    /\ ptyAlive' = IF ALLOW_CLOSE_LEAK_PTY THEN TRUE ELSE FALSE
    /\ attached' = {}
    /\ UNCHANGED <<seq, lastPublishedSeq, writeGrants, ticketState,
                   invalidAttached, ungrantedWrite, seqRegressed>>

Next ==
    \/ \E p \in Principals :
        \/ IssueTicket(p)
        \/ ExpireTicket(p)
        \/ AttachValid(p)
        \/ AttachInvalid(p)
        \/ GrantWrite(p)
        \/ RevokeViewer(p)
        \/ WriteGranted(p)
        \/ WriteUngranted(p)
    \/ EmitOutput
    \/ EmitRegressedOutput
    \/ ServerRestart
    \/ ExplicitClose

Spec == Init /\ [][Next]_vars

InvTicketValidToAttach == ~invalidAttached
InvWriteRequiresGrant == ~ungrantedWrite
InvScrollbackMonotonic == ~seqRegressed /\ (seq = 0 \/ seq > lastPublishedSeq)
InvCloseTerminatesPty == (ptyState = "closed") => ~ptyAlive

=============================================================================
