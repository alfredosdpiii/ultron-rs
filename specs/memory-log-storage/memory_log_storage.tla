---- MODULE memory_log_storage ----
\* memory-log L2 (.jsonl + .idx) crash recovery, L1 index.v2 atomic swap & corrupt rebuild convergence,
\* and MemoryService cross-backend journal switching (`active`, `previous`, settlement on switch).
\*
\* Code (names a reviewer can open):
\*   crates/memory-log/src/log.rs           EventLog::append_batch (writes .jsonl then .idx),
\*                                          EventLog::event_count (trusts .idx file size if > 0 and % 8 == 0),
\*                                          read_offsets_if_valid (checks offset < log_len, NOT tail coverage),
\*                                          rebuild_offsets
\*   crates/memory-log/src/lib.rs           MemoryStore::ensure_indexed (compares event_count vs watermark)
\*   crates/memory-log/src/index_store.rs   Snapshot::open (returns None on corrupt index.v2), save (TempFile swap)
\*   crates/kernel-apis/src/memory.rs       MemoryService::load_from_store, settle_interrupted_op
\*   crates/kernel-apis/src/memory/journal.rs read_journal_inner (active + previous namespace disjointness)
\*
\* One step of the model is one file write, crash, reopen, index rebuild, or backend switch.
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  \* FALSE models current EventLog::event_count & read_offsets_if_valid (does not verify last offset reaches EOF).
  \* TRUE models verifying the last indexed line covers log_len (rebuilding .idx whenever stale).
  VALIDATE_IDX_TAIL,
  \* TRUE models current MemoryService::load_from_store (settles old active ops before parking in previous).
  \* FALSE is a broken variant that parks unsettled "started" ops in previous.
  SETTLE_ON_SWITCH,
  MAX_EVENTS

Backends == {"mlog", "memo"}

VARIABLES
  \* L2 .jsonl: sequence of event seq numbers durably written on disk.
  logSeqs,
  \* L2 .idx: sequence of 1-based positions into logSeqs recorded in .idx.
  idxEntries,
  \* Pending crash window: TRUE if .jsonl was appended but .idx has not been flushed yet.
  pendingIdx,
  \* Pending event index to append into .idx when step 2 of append_batch completes.
  pendingPos,
  \* L1 index.v2 on disk: "ok", "corrupt", or "missing".
  indexState,
  \* L1 watermark (count of events indexed in index.v2 / in-memory SearchIndex).
  watermark,
  \* Whether MemoryStore has completed ensure_indexed in this process lifetime.
  indexed,
  \* MemoryService journal: active backend namespace, active started-op count, parked previous map (ns -> unsettled?).
  activeNs,
  activeStarted,
  previousNs,
  previousUnsettled

vars == <<logSeqs, idxEntries, pendingIdx, pendingPos, indexState, watermark, indexed,
          activeNs, activeStarted, previousNs, previousUnsettled>>

init ==
  /\ logSeqs = <<>>
  /\ idxEntries = <<>>
  /\ pendingIdx = FALSE
  /\ pendingPos = 0
  /\ indexState = "missing"
  /\ watermark = 0
  /\ indexed = FALSE
  /\ activeNs = "mlog"
  /\ activeStarted = FALSE
  /\ previousNs = {}
  /\ previousUnsettled = FALSE

\* Whether read_offsets_if_valid accepts current idxEntries as valid for logSeqs.
IdxAcceptedAsValid ==
  IF Len(logSeqs) = 0 THEN TRUE
  ELSE IF Len(idxEntries) = 0 THEN FALSE
  ELSE IF VALIDATE_IDX_TAIL THEN Len(idxEntries) = Len(logSeqs) /\ idxEntries[Len(idxEntries)] = Len(logSeqs)
  ELSE \* Current code: checks only len > 0 and every offset < log_len (never checks last offset reaches EOF!)
       \A i \in 1..Len(idxEntries) : idxEntries[i] <= Len(logSeqs)

\* Result of EventLog::load_or_rebuild_offsets: returns idxEntries if valid, else rebuilds 1..Len(logSeqs).
EffectiveIdxLen ==
  IF IdxAcceptedAsValid THEN Len(idxEntries) ELSE Len(logSeqs)

\* Result of EventLog::event_count:
\* Current code trusts idx_path.len() / 8 whenever len > 0 without checking log_len tail!
EffectiveEventCount ==
  IF Len(logSeqs) = 0 THEN 0
  ELSE IF VALIDATE_IDX_TAIL THEN Len(logSeqs)
  ELSE IF Len(idxEntries) > 0 THEN Len(idxEntries)
  ELSE Len(logSeqs)

\* Step 1 of EventLog::append_batch: load_or_rebuild_offsets, assign start_seq = offsets.len(), write .jsonl.
AppendWriteLog ==
  /\ ~pendingIdx
  /\ Len(logSeqs) < MAX_EVENTS
  /\ LET rebuilt == IF IdxAcceptedAsValid THEN idxEntries ELSE [i \in 1..Len(logSeqs) |-> i]
         startSeq == Len(rebuilt)
     IN /\ logSeqs' = Append(logSeqs, startSeq)
        /\ idxEntries' = rebuilt
        /\ pendingIdx' = TRUE
        /\ pendingPos' = Len(logSeqs) + 1
        /\ UNCHANGED <<indexState, watermark, indexed, activeNs, activeStarted, previousNs, previousUnsettled>>

\* Step 2 of EventLog::append_batch: write .idx and flush; if indexed, update watermark.
AppendWriteIdx ==
  /\ pendingIdx
  /\ idxEntries' = Append(idxEntries, pendingPos)
  /\ pendingIdx' = FALSE
  /\ pendingPos' = 0
  /\ watermark' = IF indexed THEN watermark + 1 ELSE watermark
  /\ UNCHANGED <<logSeqs, indexState, indexed, activeNs, activeStarted, previousNs, previousUnsettled>>

\* Process crash at any point (including between AppendWriteLog and AppendWriteIdx!):
\* loses in-memory indexed state & pendingIdx write, leaves durable files on disk.
Crash ==
  /\ (pendingIdx \/ indexed \/ activeStarted)
  /\ pendingIdx' = FALSE
  /\ pendingPos' = 0
  /\ indexed' = FALSE
  /\ UNCHANGED <<logSeqs, idxEntries, indexState, watermark, activeNs, activeStarted, previousNs, previousUnsettled>>

\* External corruption of index.v2 on disk (truncated/bitflip).
CorruptIndexFile ==
  /\ indexState = "ok"
  /\ ~indexed
  /\ indexState' = "corrupt"
  /\ UNCHANGED <<logSeqs, idxEntries, pendingIdx, pendingPos, watermark, indexed,
                 activeNs, activeStarted, previousNs, previousUnsettled>>

\* MemoryStore::ensure_indexed on reopen:
\* If index.v2 is missing or corrupt, Snapshot::open returns None -> watermark resets to 0 and rebuilds.
\* Then compares total = event_count() against watermark; indexes [done..total-1] and saves index.v2 atomically.
EnsureIndexed ==
  /\ ~pendingIdx
  /\ ~indexed
  /\ LET baseWatermark == IF indexState = "ok" THEN watermark ELSE 0
         total == EffectiveEventCount
         newWatermark == IF total > baseWatermark THEN total ELSE baseWatermark
         rebuiltIdx == IF total > baseWatermark /\ ~IdxAcceptedAsValid
                       THEN [i \in 1..Len(logSeqs) |-> i]
                       ELSE idxEntries
     IN /\ watermark' = newWatermark
        /\ idxEntries' = rebuiltIdx
        /\ indexState' = "ok"
        /\ indexed' = TRUE
        /\ UNCHANGED <<logSeqs, pendingIdx, pendingPos, activeNs, activeStarted, previousNs, previousUnsettled>>

\* MemoryService: start a mutation on the active backend.
StartMemoryOp ==
  /\ ~activeStarted
  /\ activeStarted' = TRUE
  /\ UNCHANGED <<logSeqs, idxEntries, pendingIdx, pendingPos, indexState, watermark, indexed,
                 activeNs, previousNs, previousUnsettled>>

\* MemoryService: switch to the other backend namespace on reopen (load_from_store).
SwitchBackend ==
  /\ \E nextNs \in Backends \ {activeNs} :
       /\ previousUnsettled' = (previousUnsettled \/ (activeStarted /\ ~SETTLE_ON_SWITCH))
       /\ previousNs' = (previousNs \ {nextNs}) \cup {activeNs}
       /\ activeNs' = nextNs
       /\ activeStarted' = FALSE
       /\ UNCHANGED <<logSeqs, idxEntries, pendingIdx, pendingPos, indexState, watermark, indexed>>

Next ==
  \/ AppendWriteLog
  \/ AppendWriteIdx
  \/ Crash
  \/ CorruptIndexFile
  \/ EnsureIndexed
  \/ StartMemoryOp
  \/ SwitchBackend

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* Once ensure_indexed has run with no append in flight, L1 watermark must cover EVERY durable L2 event.
NoInvisibleEvent ==
  (indexed /\ ~pendingIdx) => watermark = Len(logSeqs)

\* Every event in .jsonl must have unique, strictly sequential seq = i - 1 (0, 1, 2, ...).
UniqueMonotonicSeq ==
  \A i \in 1..Len(logSeqs) : logSeqs[i] = i - 1

\* After corrupt index.v2 is rebuilt (EnsureIndexed), indexState is "ok" and covers at least EffectiveEventCount.
CorruptIndexConverges ==
  indexed => indexState = "ok"

\* Active backend namespace never also appears in previous.
NamespacesDisjoint ==
  activeNs \notin previousNs

\* No backend parked in previous retains unsettled "started" operations.
NoUnsettledPrevious ==
  ~previousUnsettled

====
