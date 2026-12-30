---- MODULE TextEngine ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    ALLOW_DIVERGENCE,
    ALLOW_LOST_ACK_EDIT,
    ALLOW_ANCHOR_DRIFT,
    ALLOW_FOLD_NONDET

Clients == {1, 2}
MaxCounter == 4
MaxLineage == 2
MaxSeq == 2

VARIABLES
    owner_counter,
    owner_lineage,
    owner_log,
    owner_edits,
    owner_fold_sig,
    client_counter,
    client_lineage,
    client_edits,
    client_pending,
    client_acked,
    client_next_seq,
    client_fold_sig,
    anchor_status,
    anchor_ever_deleted,
    anchor_drifted

vars == <<
    owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
    client_counter, client_lineage, client_edits, client_pending, client_acked,
    client_next_seq, client_fold_sig, anchor_status, anchor_ever_deleted, anchor_drifted
>>

Init ==
    /\ owner_counter = 0
    /\ owner_lineage = 1
    /\ owner_log = << >>
    /\ owner_edits = {}
    /\ owner_fold_sig = <<1, 0>>
    /\ client_counter = [c \in Clients |-> 0]
    /\ client_lineage = [c \in Clients |-> 1]
    /\ client_edits = [c \in Clients |-> {}]
    /\ client_pending = [c \in Clients |-> {}]
    /\ client_acked = [c \in Clients |-> {}]
    /\ client_next_seq = [c \in Clients |-> 1]
    /\ client_fold_sig = [c \in Clients |-> <<1, 0>>]
    /\ anchor_status = "live"
    /\ anchor_ever_deleted = FALSE
    /\ anchor_drifted = FALSE

LocalEdit(c) ==
    /\ client_next_seq[c] <= MaxSeq
    /\ client_pending' = [client_pending EXCEPT ![c] = @ \cup {client_next_seq[c]}]
    /\ client_next_seq' = [client_next_seq EXCEPT ![c] = @ + 1]
    /\ UNCHANGED <<
        owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
        client_counter, client_lineage, client_edits, client_acked, client_fold_sig,
        anchor_status, anchor_ever_deleted, anchor_drifted
       >>

OwnerCommitEdit(c, s) ==
    /\ owner_counter < MaxCounter
    /\ s \in client_pending[c]
    /\ client_lineage[c] = owner_lineage
    /\ <<c, s>> \notin owner_edits
    /\ owner_counter' = owner_counter + 1
    /\ owner_log' = Append(owner_log, <<"edit", owner_lineage, c, s>>)
    /\ owner_edits' = owner_edits \cup {<<c, s>>}
    /\ client_acked' = [client_acked EXCEPT ![c] = @ \cup {s}]
    /\ UNCHANGED <<
        owner_lineage, owner_fold_sig, client_counter, client_lineage, client_edits,
        client_pending, client_next_seq, client_fold_sig,
        anchor_status, anchor_ever_deleted, anchor_drifted
       >>

OwnerCommitLostAckBug(c, s) ==
    /\ ALLOW_LOST_ACK_EDIT
    /\ owner_counter < MaxCounter
    /\ s \in client_pending[c]
    /\ client_lineage[c] = owner_lineage
    /\ s \notin client_acked[c]
    /\ client_acked' = [client_acked EXCEPT ![c] = @ \cup {s}]
    /\ UNCHANGED <<
        owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
        client_counter, client_lineage, client_edits, client_pending, client_next_seq,
        client_fold_sig, anchor_status, anchor_ever_deleted, anchor_drifted
       >>

OwnerFold ==
    /\ owner_counter < MaxCounter
    /\ owner_lineage < MaxLineage
    /\ owner_counter' = owner_counter + 1
    /\ owner_lineage' = owner_lineage + 1
    /\ owner_log' = Append(owner_log, <<"fold", owner_lineage + 1, 0, 0>>)
    /\ owner_fold_sig' = <<owner_lineage + 1, 0>>
    /\ UNCHANGED <<
        owner_edits, client_counter, client_lineage, client_edits, client_pending,
        client_acked, client_next_seq, client_fold_sig,
        anchor_status, anchor_ever_deleted, anchor_drifted
       >>

ClientReceiveRow(c) ==
    /\ client_counter[c] < owner_counter
    /\ LET next_idx == client_counter[c] + 1
           row == owner_log[next_idx]
           kind == row[1]
           row_lin == row[2]
           row_c == row[3]
           row_s == row[4]
       IN
        /\ client_counter' = [client_counter EXCEPT ![c] = next_idx]
        /\ IF kind = "edit" THEN
            /\ client_edits' = [client_edits EXCEPT ![c] = @ \cup {<<row_c, row_s>>}]
            /\ client_pending' = IF row_c = c
                                 THEN [client_pending EXCEPT ![c] = @ \ {row_s}]
                                 ELSE client_pending
            /\ UNCHANGED <<client_lineage, client_fold_sig>>
           ELSE
            /\ client_lineage' = [client_lineage EXCEPT ![c] = row_lin]
            /\ client_fold_sig' = [client_fold_sig EXCEPT ![c] = <<row_lin, 0>>]
            /\ UNCHANGED <<client_edits, client_pending>>
        /\ UNCHANGED <<
            owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
            client_acked, client_next_seq, anchor_status, anchor_ever_deleted, anchor_drifted
           >>

ClientDivergeBug(c) ==
    /\ ALLOW_DIVERGENCE
    /\ client_counter[c] < owner_counter
    /\ LET next_idx == client_counter[c] + 1
           row == owner_log[next_idx]
       IN
        /\ row[1] = "edit"
        /\ client_counter' = [client_counter EXCEPT ![c] = next_idx]
        /\ client_pending' = IF row[3] = c
                             THEN [client_pending EXCEPT ![c] = @ \ {row[4]}]
                             ELSE client_pending
        /\ UNCHANGED <<
            owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
            client_lineage, client_edits, client_acked, client_next_seq, client_fold_sig,
            anchor_status, anchor_ever_deleted, anchor_drifted
           >>

ClientFoldNondetBug(c) ==
    /\ ALLOW_FOLD_NONDET
    /\ client_counter[c] < owner_counter
    /\ LET next_idx == client_counter[c] + 1
           row == owner_log[next_idx]
       IN
        /\ row[1] = "fold"
        /\ client_counter' = [client_counter EXCEPT ![c] = next_idx]
        /\ client_lineage' = [client_lineage EXCEPT ![c] = row[2]]
        /\ client_fold_sig' = [client_fold_sig EXCEPT ![c] = <<row[2], 1>>]
        /\ UNCHANGED <<
            owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
            client_edits, client_pending, client_acked, client_next_seq,
            anchor_status, anchor_ever_deleted, anchor_drifted
           >>

AnchorDelete ==
    /\ anchor_status = "live"
    /\ anchor_status' = "deleted"
    /\ anchor_ever_deleted' = TRUE
    /\ UNCHANGED <<
        owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
        client_counter, client_lineage, client_edits, client_pending, client_acked,
        client_next_seq, client_fold_sig, anchor_drifted
       >>

AnchorDriftBug ==
    /\ ALLOW_ANCHOR_DRIFT
    /\ anchor_status = "deleted"
    /\ anchor_status' = "live"
    /\ anchor_drifted' = TRUE
    /\ UNCHANGED <<
        owner_counter, owner_lineage, owner_log, owner_edits, owner_fold_sig,
        client_counter, client_lineage, client_edits, client_pending, client_acked,
        client_next_seq, client_fold_sig, anchor_ever_deleted
       >>

Next ==
    \/ \E c \in Clients : LocalEdit(c)
    \/ \E c \in Clients, s \in 1..MaxSeq : OwnerCommitEdit(c, s)
    \/ \E c \in Clients, s \in 1..MaxSeq : OwnerCommitLostAckBug(c, s)
    \/ OwnerFold
    \/ \E c \in Clients : ClientReceiveRow(c)
    \/ \E c \in Clients : ClientDivergeBug(c)
    \/ \E c \in Clients : ClientFoldNondetBug(c)
    \/ AnchorDelete
    \/ AnchorDriftBug

Spec == Init /\ [][Next]_vars

InvConvergence ==
    \A c \in Clients :
        (client_counter[c] = owner_counter /\ client_pending[c] = {}) =>
            (client_edits[c] = owner_edits /\ client_lineage[c] = owner_lineage)

InvNoLostAckEdit ==
    \A c \in Clients :
        \A s \in client_acked[c] : <<c, s>> \in owner_edits

InvMonotoneAnchors ==
    /\ ~anchor_drifted
    /\ (anchor_ever_deleted => anchor_status = "deleted")

InvFoldDeterminism ==
    \A c \in Clients :
        (client_counter[c] = owner_counter /\ client_lineage[c] = owner_lineage) =>
            (client_fold_sig[c] = owner_fold_sig)

====
