---- MODULE MarkdownDocs ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    ALLOW_DIVERGENCE,
    ALLOW_HISTORY_TRUNCATION,
    ALLOW_SILENT_STALE_ANCHOR,
    ALLOW_UNSAFE_PREVIEW

Clients == {"human", "agent"}
Chars == {"a", "b"}
Payloads == {"safe", "xss"}
MaxOps == 2

VARIABLES
    ops,            \* Set of acknowledged articulated ops: [id: Nat, author: Clients, ch: Chars]
    replicaApplied, \* Function Clients -> SUBSET ops (which ops each replica has applied)
    replicaText,    \* Function Clients -> Seq(Chars) (materialized text)
    history,        \* Sequence of immutable revision ids (1..N)
    anchorAlive,    \* BOOLEAN: whether the anchored target character is still present
    commentStatus,  \* "active" | "stale"
    previewInput,   \* Payloads
    previewSafe     \* BOOLEAN: whether rendered preview neutralized unsafe HTML/URLs

vars == <<ops, replicaApplied, replicaText, history, anchorAlive, commentStatus, previewInput, previewSafe>>

CanonicalSeq(opSet) ==
    \* Deterministic canonical projection over op ids (models articulated Lamport convergence)
    IF opSet = {} THEN <<>>
    ELSE IF \E o \in opSet : o.id = 1 /\ \E o2 \in opSet : o2.id = 2
         THEN << (CHOOSE o \in opSet : o.id = 1).ch, (CHOOSE o \in opSet : o.id = 2).ch >>
         ELSE << (CHOOSE o \in opSet : TRUE).ch >>

Init ==
    /\ ops = {}
    /\ replicaApplied = [c \in Clients |-> {}]
    /\ replicaText = [c \in Clients |-> <<>>]
    /\ history = <<1>>
    /\ anchorAlive = TRUE
    /\ commentStatus = "active"
    /\ previewInput = "safe"
    /\ previewSafe = TRUE

\* A client (human or agent) authors a new articulated edit and appends a new revision.
AuthorEdit(c, ch) ==
    /\ Cardinality(ops) < MaxOps
    /\ LET nextId == Cardinality(ops) + 1
           newOp == [id |-> nextId, author |-> c, ch |-> ch]
           nextOps == ops \cup {newOp}
           nextApplied == replicaApplied[c] \cup {newOp}
       IN /\ ops' = nextOps
          /\ replicaApplied' = [replicaApplied EXCEPT ![c] = nextApplied]
          /\ replicaText' = [replicaText EXCEPT ![c] = CanonicalSeq(nextApplied)]
          /\ history' = Append(history, Len(history) + 1)
          /\ UNCHANGED <<anchorAlive, commentStatus, previewInput, previewSafe>>

\* Replicate an acknowledged op to another client; broken flag allows non-canonical order divergence.
ReplicateOp(c, o) ==
    /\ o \in ops
    /\ o \notin replicaApplied[c]
    /\ LET nextApplied == replicaApplied[c] \cup {o}
           nextSeq ==
               IF ALLOW_DIVERGENCE /\ c = "agent" /\ Cardinality(nextApplied) = 2
               THEN << (CHOOSE x \in nextApplied : x.id = 2).ch, (CHOOSE x \in nextApplied : x.id = 1).ch >>
               ELSE CanonicalSeq(nextApplied)
       IN /\ replicaApplied' = [replicaApplied EXCEPT ![c] = nextApplied]
          /\ replicaText' = [replicaText EXCEPT ![c] = nextSeq]
          /\ UNCHANGED <<ops, history, anchorAlive, commentStatus, previewInput, previewSafe>>

\* Restore a prior revision: must append a new revision rather than truncating history.
RestorePrior ==
    /\ Len(history) >= 2
    /\ Len(history) < 4
    /\ IF ALLOW_HISTORY_TRUNCATION
       THEN history' = <<1>>
       ELSE history' = Append(history, Len(history) + 1)
    /\ UNCHANGED <<ops, replicaApplied, replicaText, anchorAlive, commentStatus, previewInput, previewSafe>>

\* Delete the anchored span: comment must explicitly transition to "stale".
DeleteAnchoredSpan ==
    /\ anchorAlive = TRUE
    /\ anchorAlive' = FALSE
    /\ commentStatus' = IF ALLOW_SILENT_STALE_ANCHOR THEN "active" ELSE "stale"
    /\ UNCHANGED <<ops, replicaApplied, replicaText, history, previewInput, previewSafe>>

\* Render markdown preview for a payload (including XSS payloads).
RenderPreview(p) ==
    /\ previewInput' = p
    /\ previewSafe' = IF p = "xss" /\ ALLOW_UNSAFE_PREVIEW THEN FALSE ELSE TRUE
    /\ UNCHANGED <<ops, replicaApplied, replicaText, history, anchorAlive, commentStatus>>

Next ==
    \/ \E c \in Clients, ch \in Chars : AuthorEdit(c, ch)
    \/ \E c \in Clients, o \in ops : ReplicateOp(c, o)
    \/ RestorePrior
    \/ DeleteAnchoredSpan
    \/ \E p \in Payloads : RenderPreview(p)

Spec == Init /\ [][Next]_vars

\* 1. Any two replicas that have applied the same acknowledged ops have identical text.
InvArticulatedConvergence ==
    \A c1, c2 \in Clients :
        replicaApplied[c1] = replicaApplied[c2] => replicaText[c1] = replicaText[c2]

\* 2. Revision history is strictly monotonic and never truncated (restores append).
InvHistoryRestoreMonotonic ==
    /\ Len(history) >= 1
    /\ \A i \in 1..Len(history) : history[i] = i
    /\ (Cardinality(ops) > 0 => Len(history) >= Cardinality(ops) + 1)

\* 3. Once an anchor's target range is deleted, its comment is explicitly marked stale.
InvStaleAnchorExplicit ==
    (~anchorAlive) => (commentStatus = "stale")

\* 4. Rendered preview is always sanitized, even on malicious XSS payloads.
InvPreviewSanitized ==
    previewSafe = TRUE

====
