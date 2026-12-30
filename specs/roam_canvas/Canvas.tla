---------------------------- MODULE Canvas ----------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
  Peers,
  MaxClock,
  ALLOW_DIVERGENT_SCENE,
  ALLOW_CURSORS_IN_SNAPSHOT,
  ALLOW_READONLY_MUTATION,
  ALLOW_STALE_DISCONNECTED_CURSOR

VARIABLES
  role,
  connected,
  cursorPresent,
  nextClock,
  sharedLog,
  peerOps,
  peerScene,
  snapshotHasCursor,
  readonlyMutated

vars == <<
  role,
  connected,
  cursorPresent,
  nextClock,
  sharedLog,
  peerOps,
  peerScene,
  snapshotHasCursor,
  readonlyMutated
>>

Roles == {"editor", "readonly"}
Vals == {1, 2}

PeerOrder(p) == IF p = "p1" THEN 1 ELSE 2

OpBeats(a, b) ==
  \/ a.clock > b.clock
  \/ (a.clock = b.clock /\ PeerOrder(a.actor) > PeerOrder(b.actor))

WinningOp(ops) ==
  CHOOSE op \in ops : \A other \in ops : (other = op) \/ OpBeats(op, other)

ConvergedVal(ops) ==
  IF ops = {} THEN 0 ELSE WinningOp(ops).val

Init ==
  /\ role = [p \in Peers |-> "editor"]
  /\ connected = [p \in Peers |-> TRUE]
  /\ cursorPresent = [p \in Peers |-> FALSE]
  /\ nextClock = 1
  /\ sharedLog = {}
  /\ peerOps = [p \in Peers |-> {}]
  /\ peerScene = [p \in Peers |-> 0]
  /\ snapshotHasCursor = FALSE
  /\ readonlyMutated = FALSE

MoveCursor(p) ==
  /\ connected[p]
  /\ ~cursorPresent[p]
  /\ cursorPresent' = [cursorPresent EXCEPT ![p] = TRUE]
  /\ UNCHANGED <<role, connected, nextClock, sharedLog, peerOps, peerScene, snapshotHasCursor, readonlyMutated>>

Disconnect(p) ==
  /\ connected[p]
  /\ connected' = [connected EXCEPT ![p] = FALSE]
  /\ cursorPresent' =
       IF ALLOW_STALE_DISCONNECTED_CURSOR
       THEN cursorPresent
       ELSE [cursorPresent EXCEPT ![p] = FALSE]
  /\ UNCHANGED <<role, nextClock, sharedLog, peerOps, peerScene, snapshotHasCursor, readonlyMutated>>

Reconnect(p) ==
  /\ ~connected[p]
  /\ connected' = [connected EXCEPT ![p] = TRUE]
  /\ peerOps' = [peerOps EXCEPT ![p] = sharedLog]
  /\ peerScene' = [peerScene EXCEPT ![p] = ConvergedVal(sharedLog)]
  /\ UNCHANGED <<role, cursorPresent, nextClock, sharedLog, snapshotHasCursor, readonlyMutated>>

DemoteReadOnly(p) ==
  /\ role[p] = "editor"
  /\ role' = [role EXCEPT ![p] = "readonly"]
  /\ UNCHANGED <<connected, cursorPresent, nextClock, sharedLog, peerOps, peerScene, snapshotHasCursor, readonlyMutated>>

Edit(p, v) ==
  /\ connected[p]
  /\ nextClock <= MaxClock
  /\ (role[p] = "editor" \/ ALLOW_READONLY_MUTATION)
  /\ LET op == [clock |-> nextClock, actor |-> p, val |-> v]
         newPeerOps == peerOps[p] \cup {op}
     IN
       /\ nextClock' = nextClock + 1
       /\ sharedLog' = sharedLog \cup {op}
       /\ peerOps' = [peerOps EXCEPT ![p] = newPeerOps]
       /\ peerScene' = [peerScene EXCEPT ![p] = ConvergedVal(newPeerOps)]
       /\ readonlyMutated' = (readonlyMutated \/ role[p] = "readonly")
  /\ UNCHANGED <<role, connected, cursorPresent, snapshotHasCursor>>

Sync(p) ==
  /\ connected[p]
  /\ peerOps[p] /= sharedLog
  /\ peerOps' = [peerOps EXCEPT ![p] = sharedLog]
  /\ peerScene' =
       [peerScene EXCEPT ![p] =
         IF ALLOW_DIVERGENT_SCENE /\ peerScene[p] /= 0
         THEN peerScene[p]
         ELSE ConvergedVal(sharedLog)]
  /\ UNCHANGED <<role, connected, cursorPresent, nextClock, sharedLog, snapshotHasCursor, readonlyMutated>>

TakeSnapshot(p) ==
  /\ connected[p]
  /\ snapshotHasCursor' =
       IF ALLOW_CURSORS_IN_SNAPSHOT /\ (\E q \in Peers : cursorPresent[q])
       THEN TRUE
       ELSE snapshotHasCursor
  /\ UNCHANGED <<role, connected, cursorPresent, nextClock, sharedLog, peerOps, peerScene, readonlyMutated>>

Next ==
  \/ \E p \in Peers : MoveCursor(p)
  \/ \E p \in Peers : Disconnect(p)
  \/ \E p \in Peers : Reconnect(p)
  \/ \E p \in Peers : DemoteReadOnly(p)
  \/ \E p \in Peers, v \in Vals : Edit(p, v)
  \/ \E p \in Peers : Sync(p)
  \/ \E p \in Peers : TakeSnapshot(p)

Spec == Init /\ [][Next]_vars

InvSceneConvergent ==
  \A p, q \in Peers : (peerOps[p] = peerOps[q]) => (peerScene[p] = peerScene[q])

InvCursorsExcludedFromSnapshot ==
  ~snapshotHasCursor

InvReadOnlyBlocksMutation ==
  ~readonlyMutated

InvDisconnectedCursorExpires ==
  \A p \in Peers : ~connected[p] => ~cursorPresent[p]

=============================================================================
