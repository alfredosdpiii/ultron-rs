---- MODULE file_lock ----
\* Multi-process directory lock (`config::lock`) used by settings, auth, oauth, daemon, review state,
\* and cold-start read-modify-write in `SettingsManager::persist`.
\*
\* Code (names a reviewer can open):
\*   crates/config/src/lock.rs      try_acquire (create_dir, check mtime > stale, remove_dir_all, retry create_dir),
\*                                  LockGuard::drop (unconditional remove_dir(&self.path))
\*   crates/config/src/settings.rs  SettingsManager::persist (when !path.exists(), reads empty {} and computes merged
\*                                  BEFORE acquiring lock, then writes merged without re-reading under lock)
\*   crates/review/src/state.rs     StateStore::update (read-modify-write under config::lock)
\*
\* Three modeled bugs in current code:
\* 1. Stale takeover race (try_acquire): two contenders both observe age > stale; winner removes stale dir and
\*    creates fresh dir (new inode), then loser calls remove_dir_all(lock_path) deleting winner's fresh lock
\*    and creates its own -> both hold the lock simultaneously (even with ALLOW_STALL = FALSE).
\* 2. Unchecked Drop (LockGuard::drop): stalled holder A whose lock was taken over after stale drops LockGuard
\*    and calls remove_dir(&self.path), deleting B's fresh lock so C acquires concurrently with B.
\* 3. Cold-start settings RMW (SettingsManager::persist): two processes saving disjoint keys to a nonexistent
\*    settings.json both read {} before locking, then sequentially write -> first writer's key is lost.
EXTENDS Naturals, FiniteSets

CONSTANTS
  \* FALSE models current try_acquire (remove_dir_all by path).
  \* TRUE models atomic stale-dir quarantine (rename lock_path -> unique temp dir before remove_dir_all).
  ATOMIC_STALE_RENAME,
  \* FALSE models current LockGuard::drop (unconditional remove_dir(&self.path)).
  \* TRUE models verifying directory inode matches acquired inode before removing.
  CHECK_OWNER_ON_DROP,
  \* FALSE models current SettingsManager::persist (reads before locking when file does not exist).
  \* TRUE models creating parent dir + acquiring lock BEFORE reading existing settings.
  LOCK_BEFORE_READ_COLD,
  \* TRUE allows a live holder (with update=None) to stall past the stale threshold.
  ALLOW_STALL

Procs == {"P1", "P2", "P3"}

VARIABLES
  lockIno,
  lockStale,
  nextIno,
  pc,
  sawIno,
  heldIno,
  readKeys,
  diskKeys,
  committed,
  stoleDrop,
  \* Tracks whether a process entered "held" while another non-stalled holder still held a fresh lock.
  freshBreakIn

vars == <<lockIno, lockStale, nextIno, pc, sawIno, heldIno, readKeys, diskKeys, committed, stoleDrop, freshBreakIn>>

init ==
  /\ lockIno \in {0, 1}
  /\ lockStale = (lockIno = 1)
  /\ nextIno = lockIno + 1
  /\ pc = [p \in Procs |-> "idle"]
  /\ sawIno = [p \in Procs |-> 0]
  /\ heldIno = [p \in Procs |-> 0]
  /\ readKeys = [p \in Procs |-> {}]
  /\ diskKeys = {}
  /\ committed = {}
  /\ stoleDrop = FALSE
  /\ freshBreakIn = FALSE

ColdReadBeforeLock(p) ==
  /\ ~LOCK_BEFORE_READ_COLD
  /\ pc[p] = "idle"
  /\ diskKeys = {}
  /\ pc' = [pc EXCEPT ![p] = "read_cold"]
  /\ readKeys' = [readKeys EXCEPT ![p] = {}]
  /\ UNCHANGED <<lockIno, lockStale, nextIno, sawIno, heldIno, diskKeys, committed, stoleDrop, freshBreakIn>>

AcquireFresh(p) ==
  /\ pc[p] \in {"idle", "read_cold"}
  /\ lockIno = 0
  /\ nextIno <= 5
  /\ LET otherFresh == \E q \in Procs \ {p} : pc[q] = "held" /\ stoleDrop
     IN /\ lockIno' = nextIno
        /\ lockStale' = FALSE
        /\ nextIno' = nextIno + 1
        /\ heldIno' = [heldIno EXCEPT ![p] = nextIno]
        /\ readKeys' = [readKeys EXCEPT ![p] = IF pc[p] = "read_cold" THEN readKeys[p] ELSE diskKeys]
        /\ pc' = [pc EXCEPT ![p] = "held"]
        /\ freshBreakIn' = (freshBreakIn \/ otherFresh)
        /\ UNCHANGED <<sawIno, diskKeys, committed, stoleDrop>>

ObserveStale(p) ==
  /\ pc[p] \in {"idle", "read_cold"}
  /\ lockIno > 0
  /\ lockStale
  /\ sawIno' = [sawIno EXCEPT ![p] = lockIno]
  /\ pc' = [pc EXCEPT ![p] = "saw_stale"]
  /\ UNCHANGED <<lockIno, lockStale, nextIno, heldIno, readKeys, diskKeys, committed, stoleDrop, freshBreakIn>>

RecoverStaleAndAcquire(p) ==
  /\ pc[p] = "saw_stale"
  /\ nextIno <= 5
  /\ IF ATOMIC_STALE_RENAME
     THEN IF lockIno = sawIno[p]
          THEN /\ lockIno' = nextIno
               /\ lockStale' = FALSE
               /\ nextIno' = nextIno + 1
               /\ heldIno' = [heldIno EXCEPT ![p] = nextIno]
               /\ readKeys' = [readKeys EXCEPT ![p] = IF pc[p] = "read_cold" THEN readKeys[p] ELSE diskKeys]
               /\ pc' = [pc EXCEPT ![p] = "held"]
               /\ UNCHANGED <<sawIno, diskKeys, committed, stoleDrop, freshBreakIn>>
          ELSE /\ pc' = [pc EXCEPT ![p] = "idle"]
               /\ sawIno' = [sawIno EXCEPT ![p] = 0]
               /\ UNCHANGED <<lockIno, lockStale, nextIno, heldIno, readKeys, diskKeys, committed, stoleDrop, freshBreakIn>>
     ELSE /\ LET overwroteFresh == lockIno # sawIno[p] /\ ~lockStale /\ \E q \in Procs \ {p} : pc[q] = "held" /\ heldIno[q] = lockIno
             IN /\ freshBreakIn' = (freshBreakIn \/ overwroteFresh)
                /\ lockIno' = nextIno
                /\ lockStale' = FALSE
                /\ nextIno' = nextIno + 1
                /\ heldIno' = [heldIno EXCEPT ![p] = nextIno]
                /\ readKeys' = [readKeys EXCEPT ![p] = diskKeys]
                /\ pc' = [pc EXCEPT ![p] = "held"]
                /\ UNCHANGED <<sawIno, diskKeys, committed, stoleDrop>>

HolderStallsPastStale(p) ==
  /\ ALLOW_STALL
  /\ pc[p] = "held"
  /\ lockIno = heldIno[p]
  /\ ~lockStale
  /\ lockStale' = TRUE
  /\ UNCHANGED <<lockIno, nextIno, pc, sawIno, heldIno, readKeys, diskKeys, committed, stoleDrop, freshBreakIn>>

WriteSettings(p) ==
  /\ pc[p] = "held"
  /\ diskKeys' = readKeys[p] \cup {p}
  /\ committed' = committed \cup {p}
  /\ pc' = [pc EXCEPT ![p] = "wrote"]
  /\ UNCHANGED <<lockIno, lockStale, nextIno, sawIno, heldIno, readKeys, stoleDrop, freshBreakIn>>

DropLock(p) ==
  /\ pc[p] = "wrote"
  /\ LET otherLive == lockIno # 0 /\ lockIno # heldIno[p]
                      /\ \E q \in Procs \ {p} : pc[q] \in {"held", "wrote"} /\ heldIno[q] = lockIno
     IN IF CHECK_OWNER_ON_DROP
        THEN /\ lockIno' = IF lockIno = heldIno[p] THEN 0 ELSE lockIno
             /\ lockStale' = IF lockIno = heldIno[p] THEN FALSE ELSE lockStale
             /\ pc' = [pc EXCEPT ![p] = "done"]
             /\ heldIno' = [heldIno EXCEPT ![p] = 0]
             /\ UNCHANGED <<nextIno, sawIno, readKeys, diskKeys, committed, stoleDrop, freshBreakIn>>
        ELSE /\ stoleDrop' = (stoleDrop \/ otherLive)
             /\ lockIno' = 0
             /\ lockStale' = FALSE
             /\ pc' = [pc EXCEPT ![p] = "done"]
             /\ heldIno' = [heldIno EXCEPT ![p] = 0]
             /\ UNCHANGED <<nextIno, sawIno, readKeys, diskKeys, committed, freshBreakIn>>

Next ==
  \E p \in Procs :
    \/ ColdReadBeforeLock(p)
    \/ AcquireFresh(p)
    \/ ObserveStale(p)
    \/ RecoverStaleAndAcquire(p)
    \/ HolderStallsPastStale(p)
    \/ WriteSettings(p)
    \/ DropLock(p)

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* No two processes hold the lock simultaneously when no holder stalled past stale.
MutualExclusion ==
  Cardinality({p \in Procs : pc[p] = "held"}) <= 1

\* Every committed process's key remains present in diskKeys (no lost RMW update).
NoLostUpdate ==
  committed \subseteq diskKeys

\* LockGuard::drop never removes a lock directory owned by a different live holder.
OwnerOnlyRelease == ~stoleDrop

\* No contender ever breaks into a fresh (non-stale) lock held by another active process.
NoFreshBreakIn == ~freshBreakIn

====
