---- MODULE ChordReactor ----
EXTENDS Naturals, Sequences

\* Formal model of the PR-09 Chord reactive view reactor (`crates/roam-data/src/{view,reactor}/`).
\*
\* Proves:
\*   1. NoDeltaBeforeSnapshot: no subscriber ever delivers a delta before receiving an initial snapshot.
\*   2. ContiguousOrReset: every delivered delta advances from the subscriber's exact current cursor,
\*      or is preceded by an explicit resnapshot reset (on retention gap or queue overflow).
\*   3. BoundedQueues: every subscriber's outbound frame queue stays within MaxQueue.

CONSTANTS
    ALLOW_DELTA_BEFORE_SNAPSHOT,
    ALLOW_UNBOUNDED_QUEUE

VARIABLES
    rev,
    subscribed,
    snap_sent,
    client_has_snap,
    server_cursor,
    client_rev,
    queue,
    delta_before_snap_err,
    contiguous_err

Subs == {1, 2}
MaxRev == 4
Retention == 2
MaxQueue == 2

vars == <<rev, subscribed, snap_sent, client_has_snap, server_cursor, client_rev, queue, delta_before_snap_err, contiguous_err>>

SnapFrame(r) == [kind |-> "snap", from |-> r, to |-> r]
DeltaFrame(f, t) == [kind |-> "delta", from |-> f, to |-> t]

Init ==
    /\ rev = 0
    /\ subscribed = [s \in Subs |-> FALSE]
    /\ snap_sent = [s \in Subs |-> FALSE]
    /\ client_has_snap = [s \in Subs |-> FALSE]
    /\ server_cursor = [s \in Subs |-> 0]
    /\ client_rev = [s \in Subs |-> 0]
    /\ queue = [s \in Subs |-> <<>>]
    /\ delta_before_snap_err = FALSE
    /\ contiguous_err = FALSE

Commit ==
    /\ rev < MaxRev
    /\ rev' = rev + 1
    /\ UNCHANGED <<subscribed, snap_sent, client_has_snap, server_cursor, client_rev, queue, delta_before_snap_err, contiguous_err>>

Subscribe(s) ==
    /\ ~subscribed[s]
    /\ subscribed' = [subscribed EXCEPT ![s] = TRUE]
    /\ snap_sent' = [snap_sent EXCEPT ![s] = TRUE]
    /\ server_cursor' = [server_cursor EXCEPT ![s] = rev]
    /\ queue' = [queue EXCEPT ![s] = <<SnapFrame(rev)>>]
    /\ UNCHANGED <<rev, client_has_snap, client_rev, delta_before_snap_err, contiguous_err>>

SubscribeNoSnapBug(s) ==
    /\ ALLOW_DELTA_BEFORE_SNAPSHOT
    /\ ~subscribed[s]
    /\ subscribed' = [subscribed EXCEPT ![s] = TRUE]
    /\ snap_sent' = [snap_sent EXCEPT ![s] = FALSE]
    /\ server_cursor' = [server_cursor EXCEPT ![s] = rev]
    /\ queue' = [queue EXCEPT ![s] = <<>>]
    /\ UNCHANGED <<rev, client_has_snap, client_rev, delta_before_snap_err, contiguous_err>>

SendUpdate(s) ==
    /\ subscribed[s]
    /\ server_cursor[s] < rev
    /\ (snap_sent[s] \/ ALLOW_DELTA_BEFORE_SNAPSHOT)
    /\ LET is_gap == (rev - server_cursor[s]) > Retention
           is_full == Len(queue[s]) >= MaxQueue
       IN
       IF is_full /\ ~ALLOW_UNBOUNDED_QUEUE THEN
           /\ queue' = [queue EXCEPT ![s] = <<SnapFrame(rev)>>]
           /\ server_cursor' = [server_cursor EXCEPT ![s] = rev]
           /\ snap_sent' = [snap_sent EXCEPT ![s] = TRUE]
       ELSE IF is_gap THEN
           /\ queue' = [queue EXCEPT ![s] = Append(queue[s], SnapFrame(rev))]
           /\ server_cursor' = [server_cursor EXCEPT ![s] = rev]
           /\ snap_sent' = [snap_sent EXCEPT ![s] = TRUE]
       ELSE
           /\ queue' = [queue EXCEPT ![s] = Append(queue[s], DeltaFrame(server_cursor[s], rev))]
           /\ server_cursor' = [server_cursor EXCEPT ![s] = rev]
           /\ snap_sent' = snap_sent
    /\ UNCHANGED <<rev, subscribed, client_has_snap, client_rev, delta_before_snap_err, contiguous_err>>

Deliver(s) ==
    /\ subscribed[s]
    /\ Len(queue[s]) > 0
    /\ LET frame == Head(queue[s])
           rest == Tail(queue[s])
       IN
       /\ queue' = [queue EXCEPT ![s] = rest]
       /\ IF frame.kind = "snap" THEN
              /\ client_has_snap' = [client_has_snap EXCEPT ![s] = TRUE]
              /\ client_rev' = [client_rev EXCEPT ![s] = frame.to]
              /\ delta_before_snap_err' = delta_before_snap_err
              /\ contiguous_err' = contiguous_err
          ELSE
              /\ client_has_snap' = client_has_snap
              /\ client_rev' = [client_rev EXCEPT ![s] = frame.to]
              /\ delta_before_snap_err' = (delta_before_snap_err \/ ~client_has_snap[s])
              /\ contiguous_err' = (contiguous_err \/ (client_has_snap[s] /\ frame.from /= client_rev[s]))
    /\ UNCHANGED <<rev, subscribed, snap_sent, server_cursor>>

Unsubscribe(s) ==
    /\ subscribed[s]
    /\ subscribed' = [subscribed EXCEPT ![s] = FALSE]
    /\ snap_sent' = [snap_sent EXCEPT ![s] = FALSE]
    /\ client_has_snap' = [client_has_snap EXCEPT ![s] = FALSE]
    /\ queue' = [queue EXCEPT ![s] = <<>>]
    /\ UNCHANGED <<rev, server_cursor, client_rev, delta_before_snap_err, contiguous_err>>

Next ==
    \/ Commit
    \/ \E s \in Subs :
        \/ Subscribe(s)
        \/ SubscribeNoSnapBug(s)
        \/ SendUpdate(s)
        \/ Deliver(s)
        \/ Unsubscribe(s)

Spec == Init /\ [][Next]_vars

NoDeltaBeforeSnapshot == ~delta_before_snap_err

ContiguousOrReset == ~contiguous_err

BoundedQueues == \A s \in Subs : Len(queue[s]) <= MaxQueue

====
