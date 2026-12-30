---- MODULE Registry ----
\* Formal model of Ultron Roam PR-14 in-process built-in plugin registry (`OfferRegistry` &
\* `GenerationManager`): staged-vs-committed offer visibility, atomic cyclic preregistration
\* (`pi.chrome` <-> `pi.things`), zero-leak rollback on registration/start failure, and
\* stale-handle fencing across generation replacement and disposal.
EXTENDS Naturals, FiniteSets

CONSTANTS
  MaxGen,                   \* e.g. 2
  SAFE_COMMIT_VISIBILITY,   \* TRUE: staged offers never resolve before atomic commit
  SAFE_CYCLIC_ATOMIC,       \* TRUE: cyclic pair commits only once both peers preregister
  SAFE_ROLLBACK_CLEAN,      \* TRUE: failed registration/start leaves zero dangling offers
  SAFE_STALE_FENCE          \* TRUE: handles from superseded/disposed generations are fenced

CyclicPeers == {"chrome", "things"}

VARIABLES
  activeGen,                \* 0 (none) or 1..MaxGen
  nextGen,                  \* 1..(MaxGen + 1) monotonic allocator
  stagingGen,               \* 0 (idle) or 1..MaxGen
  stagePhase,               \* "idle" | "prereg_p1" | "prereg_both"
  stagedOffers,             \* subset of CyclicPeers currently staged
  committedOffers,          \* subset of CyclicPeers committed for activeGen
  disposedGens,             \* subset of 1..MaxGen superseded or disposed
  issuedHandles,            \* subset of 1..MaxGen for which handles were resolved while active
  danglingOffers,           \* subset of CyclicPeers leaked by a failed registration rollback
  resolvedUncommitted,      \* TRUE if a caller resolved an uncommitted staged offer
  staleCallSucceeded        \* TRUE if a call using a superseded/disposed generation handle succeeded

vars == <<
  activeGen, nextGen, stagingGen, stagePhase, stagedOffers,
  committedOffers, disposedGens, issuedHandles, danglingOffers,
  resolvedUncommitted, staleCallSucceeded
>>

TypeOK ==
  /\ activeGen \in 0..MaxGen
  /\ nextGen \in 1..(MaxGen + 1)
  /\ stagingGen \in 0..MaxGen
  /\ stagePhase \in {"idle", "prereg_p1", "prereg_both"}
  /\ stagedOffers \subseteq CyclicPeers
  /\ committedOffers \subseteq CyclicPeers
  /\ disposedGens \subseteq 1..MaxGen
  /\ issuedHandles \subseteq 1..MaxGen
  /\ danglingOffers \subseteq CyclicPeers
  /\ resolvedUncommitted \in BOOLEAN
  /\ staleCallSucceeded \in BOOLEAN

Init ==
  /\ activeGen = 0
  /\ nextGen = 1
  /\ stagingGen = 0
  /\ stagePhase = "idle"
  /\ stagedOffers = {}
  /\ committedOffers = {}
  /\ disposedGens = {}
  /\ issuedHandles = {}
  /\ danglingOffers = {}
  /\ resolvedUncommitted = FALSE
  /\ staleCallSucceeded = FALSE

\* Begin staging a new candidate generation for the cyclic peer group.
BeginStage ==
  /\ stagePhase = "idle"
  /\ nextGen <= MaxGen
  /\ stagingGen' = nextGen
  /\ nextGen' = nextGen + 1
  /\ stagePhase' = "prereg_p1"
  /\ stagedOffers' = {"chrome"}
  /\ UNCHANGED <<
       activeGen, committedOffers, disposedGens, issuedHandles,
       danglingOffers, resolvedUncommitted, staleCallSucceeded
     >>

\* Second peer of cyclic group completes preregistration before start/commit.
CompleteCyclicPrereg ==
  /\ stagePhase = "prereg_p1"
  /\ stagePhase' = "prereg_both"
  /\ stagedOffers' = CyclicPeers
  /\ UNCHANGED <<
       activeGen, nextGen, stagingGen, committedOffers, disposedGens,
       issuedHandles, danglingOffers, resolvedUncommitted, staleCallSucceeded
     >>

\* Caller attempts to resolve an offer while staging is in progress.
ResolveDuringStage ==
  /\ stagePhase \in {"prereg_p1", "prereg_both"}
  /\ stagedOffers # {}
  /\ IF SAFE_COMMIT_VISIBILITY
       THEN UNCHANGED resolvedUncommitted
       ELSE resolvedUncommitted' = TRUE
  /\ UNCHANGED <<
       activeGen, nextGen, stagingGen, stagePhase, stagedOffers,
       committedOffers, disposedGens, issuedHandles, danglingOffers,
       staleCallSucceeded
     >>

\* Commit staged generation atomically, superseding any prior active generation.
CommitStaged ==
  /\ \/ stagePhase = "prereg_both"
     \/ (~SAFE_CYCLIC_ATOMIC /\ stagePhase = "prereg_p1")
  /\ activeGen' = stagingGen
  /\ committedOffers' = stagedOffers
  /\ disposedGens' = IF activeGen > 0 THEN disposedGens \cup {activeGen} ELSE disposedGens
  /\ stagingGen' = 0
  /\ stagePhase' = "idle"
  /\ stagedOffers' = {}
  /\ UNCHANGED <<
       nextGen, issuedHandles, danglingOffers, resolvedUncommitted, staleCallSucceeded
     >>

\* Registration or start fails: abort staging and roll back SQLite + offers.
FailAndRollback ==
  /\ stagePhase \in {"prereg_p1", "prereg_both"}
  /\ stagingGen' = 0
  /\ stagePhase' = "idle"
  /\ stagedOffers' = {}
  /\ danglingOffers' = IF SAFE_ROLLBACK_CLEAN THEN danglingOffers ELSE danglingOffers \cup stagedOffers
  /\ UNCHANGED <<
       activeGen, nextGen, committedOffers, disposedGens, issuedHandles,
       resolvedUncommitted, staleCallSucceeded
     >>

\* Caller resolves a handle from the currently committed generation.
IssueHandle ==
  /\ activeGen > 0
  /\ committedOffers # {}
  /\ issuedHandles' = issuedHandles \cup {activeGen}
  /\ UNCHANGED <<
       activeGen, nextGen, stagingGen, stagePhase, stagedOffers,
       committedOffers, disposedGens, danglingOffers,
       resolvedUncommitted, staleCallSucceeded
     >>

\* Dispose the currently active generation (e.g., shutdown or unload).
DisposeActive ==
  /\ activeGen > 0
  /\ disposedGens' = disposedGens \cup {activeGen}
  /\ activeGen' = 0
  /\ committedOffers' = {}
  /\ UNCHANGED <<
       nextGen, stagingGen, stagePhase, stagedOffers, issuedHandles,
       danglingOffers, resolvedUncommitted, staleCallSucceeded
     >>

\* Caller invokes a previously issued handle for generation g.
InvokeHandle(g) ==
  /\ g \in issuedHandles
  /\ IF g # activeGen \/ g \in disposedGens
       THEN IF SAFE_STALE_FENCE
              THEN UNCHANGED staleCallSucceeded
              ELSE staleCallSucceeded' = TRUE
       ELSE UNCHANGED staleCallSucceeded
  /\ UNCHANGED <<
       activeGen, nextGen, stagingGen, stagePhase, stagedOffers,
       committedOffers, disposedGens, issuedHandles, danglingOffers,
       resolvedUncommitted
     >>

Next ==
  \/ BeginStage
  \/ CompleteCyclicPrereg
  \/ ResolveDuringStage
  \/ CommitStaged
  \/ FailAndRollback
  \/ IssueHandle
  \/ DisposeActive
  \/ \E g \in 1..MaxGen : InvokeHandle(g)

Spec == Init /\ [][Next]_vars

\* 4 required PR-14 invariants:
InvOnlyCommittedResolves == ~resolvedUncommitted
InvCyclicOffersAtomic == activeGen > 0 => (committedOffers = {} \/ committedOffers = CyclicPeers)
InvFailedRegLeavesZeroDangling == danglingOffers = {}
InvStaleHandleFenced == ~staleCallSucceeded

====
