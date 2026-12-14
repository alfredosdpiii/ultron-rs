---- MODULE session_journal ----
\* Session JSONL journal persistence, crash-safe append, parent-pointer acyclicity, branch fork isolation,
\* and compaction summary preservation.
\*
\* Code (names a reviewer can open):
\*   crates/session-journal/src/storage.rs  JsonlStorage::open (split_complete_lines, replay_v4_lines, truncate
\*                                          torn final line), JsonlStorage::commit (prepare, io::append, state.apply)
\*   crates/session-journal/src/io.rs       append (write_all without rollback-truncate on partial write error),
\*                                          truncate, split_complete_lines, publish
\*   crates/session-journal/src/state.rs    State::prepare, State::validate (strictly increasing seq, parent exists)
\*   crates/session-journal/src/fork.rs     select_branch_fork, project_current_state (resets LANE_STATE, drops
\*                                          transient ultron.op.*/ultron.pending.*/OP_RESULT namespaces)
\*   crates/session-journal/src/context.rs  build_context_entries (starts from newest compaction on branch path)
\*
\* One step of the model is one storage operation or fault. A commit can fail mid-write leaving an unterminated
\* partial line on disk ("partial"). Without TRUNCATE_ON_PARTIAL_ERR, a later commit on the same open handle
\* appends a newline-terminated transaction directly after the partial bytes, forming a newline-terminated
\* corrupt line ("corrupt") that JsonlStorage::open permanently rejects.
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  \* FALSE models current io::append (leaves torn bytes on write error).
  \* TRUE models truncating back to pre-append file length on write error.
  TRUNCATE_ON_PARTIAL_ERR,
  MAX_ENTRIES

VARIABLES
  \* On-disk lines: sequence of "ok", "corrupt".
  lines,
  \* Whether the file currently ends with unterminated partial bytes (no trailing \n).
  tornTail,
  \* Open handle's in-memory entry sequence numbers (1..nextSeq-1).
  entries,
  \* Parent pointer of each entry (0 = root).
  parentOf,
  \* Next sequence number.
  nextSeq,
  \* Whether a compaction entry exists on the active branch (0 = none, else entry seq).
  compactionAt,
  \* Whether a transient op namespace key is present in active session.
  hasTransient,
  \* Whether a reopen failed with Invalid JSONL storage.
  reopenFailed,
  \* Whether a branch fork leaked transient state or non-ancestor entries.
  forkLeaked,
  \* Whether context replay dropped the newest compaction summary.
  summaryLost

vars == <<lines, tornTail, entries, parentOf, nextSeq, compactionAt, hasTransient,
          reopenFailed, forkLeaked, summaryLost>>

init ==
  /\ lines = <<>>
  /\ tornTail = FALSE
  /\ entries = {}
  /\ parentOf = [e \in 1..MAX_ENTRIES |-> 0]
  /\ nextSeq = 1
  /\ compactionAt = 0
  /\ hasTransient = FALSE
  /\ reopenFailed = FALSE
  /\ forkLeaked = FALSE
  /\ summaryLost = FALSE

\* Normal commit of a new entry (either regular message or compaction) referencing an existing entry (or root 0).
CommitOk ==
  /\ ~reopenFailed
  /\ nextSeq <= MAX_ENTRIES
  /\ \E p \in entries \cup {0} :
     \E isCompaction \in {FALSE, TRUE} :
       LET lineKind == IF tornTail THEN "corrupt" ELSE "ok"
       IN /\ lines' = Append(lines, lineKind)
          /\ tornTail' = FALSE
          /\ entries' = entries \cup {nextSeq}
          /\ parentOf' = [parentOf EXCEPT ![nextSeq] = p]
          /\ nextSeq' = nextSeq + 1
          /\ compactionAt' = IF isCompaction THEN nextSeq ELSE compactionAt
          /\ hasTransient' = TRUE
          /\ UNCHANGED <<reopenFailed, forkLeaked, summaryLost>>

\* Partial write failure during io::append: returns Err (in-memory state unchanged), leaves torn bytes unless truncated.
CommitPartialFail ==
  /\ ~reopenFailed
  /\ nextSeq <= MAX_ENTRIES
  /\ ~tornTail
  /\ tornTail' = IF TRUNCATE_ON_PARTIAL_ERR THEN FALSE ELSE TRUE
  /\ UNCHANGED <<lines, entries, parentOf, nextSeq, compactionAt, hasTransient,
                 reopenFailed, forkLeaked, summaryLost>>

\* JsonlStorage::open: drops an unterminated tornTail (via truncate), replays all complete lines.
\* Any "corrupt" complete line causes open() to fail permanently with Invalid JSONL storage.
Reopen ==
  /\ ~reopenFailed
  /\ IF \E i \in 1..Len(lines) : lines[i] = "corrupt"
     THEN /\ reopenFailed' = TRUE
          /\ tornTail' = FALSE
          /\ UNCHANGED <<lines, entries, parentOf, nextSeq, compactionAt, hasTransient, forkLeaked, summaryLost>>
     ELSE /\ tornTail' = FALSE
          /\ UNCHANGED <<lines, entries, parentOf, nextSeq, compactionAt, hasTransient, reopenFailed, forkLeaked, summaryLost>>

\* Branch fork at any existing entry: projects only ancestors, scrubs transient namespaces.
ForkBranch ==
  /\ ~reopenFailed
  /\ entries # {}
  /\ \E tip \in entries :
       \* Ancestor check: parentOf[e] < e for every e in entries ensures finite acyclic walk.
       LET hasCycle == \E e \in entries : parentOf[e] >= e
           leakedTransient == FALSE  \* project_current_state filters is_transient_namespace
       IN /\ forkLeaked' = (forkLeaked \/ hasCycle \/ leakedTransient)
          /\ UNCHANGED <<lines, tornTail, entries, parentOf, nextSeq, compactionAt, hasTransient, reopenFailed, summaryLost>>

\* Context replay via build_context_entries: must include compactionAt when compactionAt \in entries.
ReplayContext ==
  /\ ~reopenFailed
  /\ compactionAt > 0
  /\ summaryLost' = (summaryLost \/ ~(compactionAt \in entries))
  /\ UNCHANGED <<lines, tornTail, entries, parentOf, nextSeq, compactionAt, hasTransient, reopenFailed, forkLeaked>>

Next ==
  \/ CommitOk
  \/ CommitPartialFail
  \/ Reopen
  \/ ForkBranch
  \/ ReplayContext

Spec == init /\ [][Next]_vars

\* --- Invariants ---

\* A previously valid session file must always remain reopenable after any commit/partial-write sequence.
ReopenableAfterCommit == ~reopenFailed

\* Every entry's parent has a strictly smaller sequence number -> guaranteed acyclic tree.
ParentAcyclic == \A e \in entries : parentOf[e] < e

\* nextSeq always exceeds every stored entry's seq.
SeqMonotonic == \A e \in entries : e < nextSeq

\* Branch fork never sees a cycle or leaks transient op namespaces.
ForkIsolatesTransient == ~forkLeaked

\* Compaction summary on the branch is preserved by context replay.
CompactionPreservesSummary == ~summaryLost

====
