---- MODULE RoamElection ----
\* Formal model of Ultron Roam PR-05 single-owner server election (`InstanceLease`),
\* monotonic epoch progression, `--replacing <pid>` restart validation, and same-inode
\* socket release on `<data>/server.sock`.
EXTENDS Naturals, FiniteSets

CONSTANTS
  Starters,                \* e.g. {"s1", "s2"}
  MaxEpoch,                \* e.g. 3
  SAFE_GUARD,              \* TRUE: flock guard + live probe before atomic rename
  SAFE_SAME_INODE_UNLINK,  \* TRUE: release verifies (dev, ino) still matches own socket
  SAFE_REPLACING_CHECK     \* TRUE: restart --replacing verifies running holder matches target

VARIABLES
  pc,                      \* [Starters -> {"idle", "probed_free", "bound_sock", "ready", "stopping", "crashed_stale"}]
  sockOwner,               \* "" or starter id currently published at server.sock
  sockIno,                 \* 0 or unique monotonic inode published at server.sock
  ownIno,                  \* [Starters -> 0..MaxIno] inode owned by starter
  nextIno,                 \* monotonic inode allocator
  epoch,                   \* persisted monotonic epoch counter
  starterEpoch,            \* [Starters -> 0..MaxEpoch] epoch held by starter
  unlinkedLiveSocket,      \* TRUE if a release deleted a socket belonging to another live owner
  badReplacing             \* TRUE if restart --replacing proceeded against stopped or wrong holder

vars == <<pc, sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket, badReplacing>>

IsLive(s) == s \in Starters /\ pc[s] \in {"bound_sock", "ready", "stopping"}

Init ==
  /\ pc = [s \in Starters |-> "idle"]
  /\ sockOwner = ""
  /\ sockIno = 0
  /\ ownIno = [s \in Starters |-> 0]
  /\ nextIno = 1
  /\ epoch = 0
  /\ starterEpoch = [s \in Starters |-> 0]
  /\ unlinkedLiveSocket = FALSE
  /\ badReplacing = FALSE

\* Starter probes server.sock.
\* Under SAFE_GUARD = TRUE, probe + rename happen atomically inside AcquireAtomic;
\* under SAFE_GUARD = FALSE, two starters can concurrently observe a free/stale socket
\* and then both bind+rename without mutual exclusion!
ProbeWithoutGuard(s) ==
  /\ ~SAFE_GUARD
  /\ pc[s] = "idle"
  /\ (sockOwner = "" \/ ~IsLive(sockOwner))
  /\ pc' = [pc EXCEPT ![s] = "probed_free"]
  /\ UNCHANGED <<sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket, badReplacing>>

PublishWithoutGuard(s) ==
  /\ ~SAFE_GUARD
  /\ pc[s] = "probed_free"
  /\ epoch < MaxEpoch
  /\ sockOwner' = s
  /\ sockIno' = nextIno
  /\ ownIno' = [ownIno EXCEPT ![s] = nextIno]
  /\ nextIno' = nextIno + 1
  /\ epoch' = epoch + 1
  /\ starterEpoch' = [starterEpoch EXCEPT ![s] = epoch + 1]
  /\ pc' = [pc EXCEPT ![s] = "bound_sock"]
  /\ UNCHANGED <<unlinkedLiveSocket, badReplacing>>

\* Atomic flock guard + live probe + temp bind + rustix::fs::rename (actual implementation).
AcquireAtomic(s) ==
  /\ SAFE_GUARD
  /\ pc[s] = "idle"
  /\ epoch < MaxEpoch
  /\ (sockOwner = "" \/ ~IsLive(sockOwner))
  /\ sockOwner' = s
  /\ sockIno' = nextIno
  /\ ownIno' = [ownIno EXCEPT ![s] = nextIno]
  /\ nextIno' = nextIno + 1
  /\ epoch' = epoch + 1
  /\ starterEpoch' = [starterEpoch EXCEPT ![s] = epoch + 1]
  /\ pc' = [pc EXCEPT ![s] = "bound_sock"]
  /\ UNCHANGED <<unlinkedLiveSocket, badReplacing>>

\* After reserving server.sock FIRST, bind TCP and transition to Running (ready).
BindTcpAndReady(s) ==
  /\ pc[s] = "bound_sock"
  /\ pc' = [pc EXCEPT ![s] = "ready"]
  /\ UNCHANGED <<sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket, badReplacing>>

\* Graceful stop request on a ready server (drops TCP first, enters stopping before releasing socket).
BeginStop(s) ==
  /\ pc[s] = "ready"
  /\ pc' = [pc EXCEPT ![s] = "stopping"]
  /\ UNCHANGED <<sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket, badReplacing>>

\* Sudden crash (SIGKILL) leaves a stale socket file on disk (process is dead, socket still present)
\* AND models a delayed cleanup path (e.g. a previously losing/reaped starter running release later).
CrashLeaveStale(s) ==
  /\ pc[s] \in {"bound_sock", "ready"}
  /\ pc' = [pc EXCEPT ![s] = "crashed_stale"]
  /\ UNCHANGED <<sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket, badReplacing>>

\* Release InstanceLease on shutdown or delayed cleanup.
\* SAFE_SAME_INODE_UNLINK = TRUE checks `sockIno = ownIno[s]` before unlinking.
\* SAFE_SAME_INODE_UNLINK = FALSE unlinks unconditionally, destroying a newer live winner's socket!
ReleaseLease(s) ==
  /\ pc[s] \in {"stopping", "crashed_stale"}
  /\ LET deletingLiveOther ==
           ~SAFE_SAME_INODE_UNLINK
           /\ sockOwner # ""
           /\ sockOwner # s
           /\ IsLive(sockOwner)
         shouldUnlink ==
           IF SAFE_SAME_INODE_UNLINK
           THEN sockIno = ownIno[s] /\ sockIno # 0
           ELSE sockIno # 0
     IN /\ unlinkedLiveSocket' = (unlinkedLiveSocket \/ deletingLiveOther)
        /\ sockOwner' = IF shouldUnlink THEN "" ELSE sockOwner
        /\ sockIno' = IF shouldUnlink THEN 0 ELSE sockIno
        /\ ownIno' = [ownIno EXCEPT ![s] = 0]
        /\ pc' = [pc EXCEPT ![s] = "idle"]
        /\ UNCHANGED <<nextIno, epoch, starterEpoch, badReplacing>>

\* Restart with `--replacing target`: must refuse unless `target` is the current live holder.
RestartReplacing(target) ==
  /\ IF SAFE_REPLACING_CHECK
     THEN /\ sockOwner = target
          /\ pc[target] = "ready"
          /\ pc' = [pc EXCEPT ![target] = "stopping"]
          /\ UNCHANGED badReplacing
     ELSE /\ (sockOwner # target \/ pc[target] # "ready")
          /\ badReplacing' = TRUE
          /\ UNCHANGED pc
  /\ UNCHANGED <<sockOwner, sockIno, ownIno, nextIno, epoch, starterEpoch, unlinkedLiveSocket>>

Next ==
  \/ \E s \in Starters :
       \/ ProbeWithoutGuard(s)
       \/ PublishWithoutGuard(s)
       \/ AcquireAtomic(s)
       \/ BindTcpAndReady(s)
       \/ BeginStop(s)
       \/ CrashLeaveStale(s)
       \/ ReleaseLease(s)
       \/ RestartReplacing(s)

Spec == Init /\ [][Next]_vars

\* --- Invariants ---

\* At most one server instance can ever be in the ready (Running) state simultaneously.
AtMostOneReadyServer ==
  Cardinality({s \in Starters : pc[s] = "ready"}) <= 1

\* Releasing a lease must NEVER unlink a socket owned by a different live server.
LiveSocketProtected == ~unlinkedLiveSocket

\* Every ready server has a positive epoch <= persisted epoch, and distinct live sockets never collide.
MonotonicEpoch ==
  \A s \in Starters : pc[s] = "ready" => (starterEpoch[s] >= 1 /\ starterEpoch[s] <= epoch)

\* `--replacing <pid>` must never proceed when stopped or targeting a non-holder PID.
ReplacingMatchesHolder == ~badReplacing

====
