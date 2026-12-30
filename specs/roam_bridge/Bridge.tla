---- MODULE Bridge ----
\* Formal model of Ultron Roam PR-17 ThirdPartyNodeHost transactional IPC bridge:
\* bounded transaction lifetimes, post-disposal write rejection, async cancellation
\* preventing commit, and generation fencing across guest reloads/restarts.
EXTENDS Naturals, FiniteSets

CONSTANTS
  MaxGen,               \* e.g. 2
  MaxTx,                \* e.g. 3 (pool of transaction IDs)
  MaxOpenTx,            \* e.g. 2 (configured concurrency bound)
  SAFE_TX_BOUND,        \* TRUE: BeginTx enforces Cardinality(OpenTx) < MaxOpenTx
  SAFE_DISPOSAL_FENCE,  \* TRUE: Dispose blocks all subsequent writes/commits
  SAFE_CANCEL_FENCE,    \* TRUE: Revoked transactions can only abort, never commit
  SAFE_GEN_FENCE        \* TRUE: Stale-generation transactions cannot commit or write

TxIds == 1..MaxTx

VARIABLES
  activeGen,            \* 1..MaxGen
  disposed,             \* BOOLEAN: TRUE when current host/generation is disposed
  txState,              \* [TxIds -> {"idle", "open", "revoked", "committed", "aborted"}]
  txGen,                \* [TxIds -> 0..MaxGen]
  postDisposalWrite,    \* BOOLEAN: TRUE if a write/commit succeeded while disposed
  revokedCommitted,     \* BOOLEAN: TRUE if a revoked tx transitioned to committed
  staleGenCommitted     \* BOOLEAN: TRUE if a tx with txGen[t] /= activeGen committed

vars == <<
  activeGen, disposed, txState, txGen,
  postDisposalWrite, revokedCommitted, staleGenCommitted
>>

OpenTx == { t \in TxIds : txState[t] \in {"open", "revoked"} }

Init ==
  /\ activeGen = 1
  /\ disposed = FALSE
  /\ txState = [t \in TxIds |-> "idle"]
  /\ txGen = [t \in TxIds |-> 0]
  /\ postDisposalWrite = FALSE
  /\ revokedCommitted = FALSE
  /\ staleGenCommitted = FALSE

BeginTx(t) ==
  /\ ~disposed
  /\ txState[t] = "idle"
  /\ (SAFE_TX_BOUND => Cardinality(OpenTx) < MaxOpenTx)
  /\ txState' = [txState EXCEPT ![t] = "open"]
  /\ txGen' = [txGen EXCEPT ![t] = activeGen]
  /\ UNCHANGED <<activeGen, disposed, postDisposalWrite, revokedCommitted, staleGenCommitted>>

CancelTx(t) ==
  /\ txState[t] = "open"
  /\ txState' = [txState EXCEPT ![t] = "revoked"]
  /\ UNCHANGED <<activeGen, disposed, txGen, postDisposalWrite, revokedCommitted, staleGenCommitted>>

CommitTx(t) ==
  /\ txState[t] \in {"open", "revoked"}
  /\ (SAFE_DISPOSAL_FENCE => ~disposed)
  /\ (SAFE_CANCEL_FENCE => txState[t] # "revoked")
  /\ (SAFE_GEN_FENCE => txGen[t] = activeGen)
  /\ txState' = [txState EXCEPT ![t] = "committed"]
  /\ postDisposalWrite' = (postDisposalWrite \/ disposed)
  /\ revokedCommitted' = (revokedCommitted \/ (txState[t] = "revoked"))
  /\ staleGenCommitted' = (staleGenCommitted \/ (txGen[t] # activeGen))
  /\ UNCHANGED <<activeGen, disposed, txGen>>

AbortTx(t) ==
  /\ txState[t] \in {"open", "revoked"}
  /\ txState' = [txState EXCEPT ![t] = "aborted"]
  /\ UNCHANGED <<activeGen, disposed, txGen, postDisposalWrite, revokedCommitted, staleGenCommitted>>

RotateGen ==
  /\ ~disposed
  /\ activeGen < MaxGen
  /\ activeGen' = activeGen + 1
  /\ UNCHANGED <<disposed, txState, txGen, postDisposalWrite, revokedCommitted, staleGenCommitted>>

DisposeHost ==
  /\ ~disposed
  /\ disposed' = TRUE
  /\ UNCHANGED <<activeGen, txState, txGen, postDisposalWrite, revokedCommitted, staleGenCommitted>>

WriteAfterDispose(t) ==
  /\ disposed
  /\ ~SAFE_DISPOSAL_FENCE
  /\ txState[t] = "open"
  /\ txGen[t] = activeGen
  /\ postDisposalWrite' = TRUE
  /\ UNCHANGED <<activeGen, disposed, txState, txGen, revokedCommitted, staleGenCommitted>>

Next ==
  \/ \E t \in TxIds : BeginTx(t)
  \/ \E t \in TxIds : CancelTx(t)
  \/ \E t \in TxIds : CommitTx(t)
  \/ \E t \in TxIds : AbortTx(t)
  \/ \E t \in TxIds : WriteAfterDispose(t)
  \/ RotateGen
  \/ DisposeHost

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ activeGen \in 1..MaxGen
  /\ disposed \in BOOLEAN
  /\ txState \in [TxIds -> {"idle", "open", "revoked", "committed", "aborted"}]
  /\ txGen \in [TxIds -> 0..MaxGen]
  /\ postDisposalWrite \in BOOLEAN
  /\ revokedCommitted \in BOOLEAN
  /\ staleGenCommitted \in BOOLEAN

InvTxBounded == Cardinality(OpenTx) <= MaxOpenTx
InvNoPostDisposalWrite == ~postDisposalWrite
InvCancelPreventsCommit == ~revokedCommitted
InvGenerationFenced == ~staleGenCommitted
====
