---- MODULE DurableStore ----
EXTENDS Naturals

\* Formal durability and consistency model for PR-07 Durable SQLite WAL store
\* (`crates/roam-data/src/durable_store/{commit,pending,mod}.rs`).
\*
\* Proves under multi-batch commits, forks, and mid-commit crashes:
\*   1. PrefixDurability: every receipted batch is durably committed and a crashed
\*      uncommitted transaction never leaks partial state into durable storage.
\*   2. ExactlyOnceKey: immutable global record IDs are committed at most once.
\*   3. ForkConsistency: every durable fork references a durably committed parent point.

CONSTANTS
    ALLOW_PARTIAL_COMMIT,
    ALLOW_DUPLICATE_KEY

VARIABLES
    step,
    durable_seq,
    durable_keys,
    durable_forks,
    tx_open,
    staged_seq,
    staged_keys,
    staged_forks,
    staged_dup,
    receipts,
    partial_commit_leaked,
    duplicate_key_committed

Keys == {1, 2, 3}
MaxSteps == 6

vars == <<
    step,
    durable_seq,
    durable_keys,
    durable_forks,
    tx_open,
    staged_seq,
    staged_keys,
    staged_forks,
    staged_dup,
    receipts,
    partial_commit_leaked,
    duplicate_key_committed
>>

Init ==
    /\ step = 0
    /\ durable_seq = 0
    /\ durable_keys = {}
    /\ durable_forks = {}
    /\ tx_open = FALSE
    /\ staged_seq = 0
    /\ staged_keys = {}
    /\ staged_forks = {}
    /\ staged_dup = FALSE
    /\ receipts = {}
    /\ partial_commit_leaked = FALSE
    /\ duplicate_key_committed = FALSE

BeginTx ==
    /\ step < MaxSteps
    /\ ~tx_open
    /\ step' = step + 1
    /\ tx_open' = TRUE
    /\ staged_seq' = durable_seq
    /\ staged_keys' = {}
    /\ staged_forks' = {}
    /\ staged_dup' = FALSE
    /\ UNCHANGED <<durable_seq, durable_keys, durable_forks, receipts, partial_commit_leaked, duplicate_key_committed>>

StageBatch(k, is_fork, parent_seq) ==
    /\ step < MaxSteps
    /\ tx_open
    /\ k \in Keys
    /\ (~is_fork \/ (parent_seq >= 1 /\ parent_seq <= staged_seq))
    /\ LET already_owned == (k \in durable_keys) \/ (k \in staged_keys)
       IN IF already_owned /\ ~ALLOW_DUPLICATE_KEY
          THEN FALSE
          ELSE /\ step' = step + 1
               /\ staged_seq' = staged_seq + 1
               /\ staged_keys' = staged_keys \cup {k}
               /\ staged_forks' = IF is_fork THEN staged_forks \cup {parent_seq} ELSE staged_forks
               /\ staged_dup' = (staged_dup \/ already_owned)
               /\ UNCHANGED <<durable_seq, durable_keys, durable_forks, tx_open, receipts, partial_commit_leaked, duplicate_key_committed>>

CommitTx ==
    /\ step < MaxSteps
    /\ tx_open
    /\ staged_seq > durable_seq
    /\ step' = step + 1
    /\ durable_seq' = staged_seq
    /\ durable_keys' = durable_keys \cup staged_keys
    /\ durable_forks' = durable_forks \cup staged_forks
    /\ duplicate_key_committed' = (duplicate_key_committed \/ staged_dup \/ ((durable_keys \cap staged_keys) # {}))
    /\ receipts' = receipts \cup (durable_seq + 1 .. staged_seq)
    /\ tx_open' = FALSE
    /\ staged_seq' = staged_seq
    /\ staged_keys' = {}
    /\ staged_forks' = {}
    /\ staged_dup' = FALSE
    /\ UNCHANGED partial_commit_leaked

CrashTx ==
    /\ step < MaxSteps
    /\ tx_open
    /\ staged_seq > durable_seq
    /\ step' = step + 1
    /\ tx_open' = FALSE
    /\ staged_seq' = durable_seq
    /\ staged_keys' = {}
    /\ staged_forks' = {}
    /\ staged_dup' = FALSE
    /\ IF ALLOW_PARTIAL_COMMIT
       THEN /\ durable_keys' = durable_keys \cup staged_keys
            /\ partial_commit_leaked' = TRUE
            /\ UNCHANGED <<durable_seq, durable_forks, receipts, duplicate_key_committed>>
       ELSE /\ UNCHANGED <<durable_seq, durable_keys, durable_forks, receipts, partial_commit_leaked, duplicate_key_committed>>

Done ==
    /\ step = MaxSteps
    /\ UNCHANGED vars

Next ==
    \/ BeginTx
    \/ (\E k \in Keys : StageBatch(k, FALSE, 0))
    \/ (\E k \in Keys, p \in 1..MaxSteps : StageBatch(k, TRUE, p))
    \/ CommitTx
    \/ CrashTx
    \/ Done

PrefixDurability ==
    /\ ~partial_commit_leaked
    /\ (\A r \in receipts : r >= 1 /\ r <= durable_seq)

ExactlyOnceKey ==
    ~duplicate_key_committed

ForkConsistency ==
    \A f \in durable_forks : f >= 1 /\ f <= durable_seq

====
