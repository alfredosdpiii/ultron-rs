# Tier-2 AnTT Formal Verification Map (13 TLA+ Specifications)

Once the Rattle toolchain (`build/rattle`) is bootstrapped and all 71 Bazel targets pass
Tier-1 automatic memory-safety verification (`proved = True`), each of the 13 TLA+ modules
in `../repo/specs/*/*.tla` promotes its target production module to `.rt` + `.antt` specs
and proofs:

| # | TLA+ Spec (`repo/specs/...`) | Target Crate (`ultron-rattle/crates/...`) | Core Invariants |
|---|---|---|---|
| 1 | `session-journal/session_journal.tla` | `crates/session-journal` | `ReopenableAfterCommit`, `ParentAcyclic`, `SeqMonotonic`, `ForkIsolatesTransient`, `CompactionPreservesSummary` |
| 2 | `memory-log-storage/memory_log_storage.tla` | `crates/memory-log` | `NoInvisibleEvent`, `UniqueMonotonicSeq`, `CorruptIndexConverges`, `NamespacesDisjoint`, `NoUnsettledPrevious` |
| 3 | `file-lock/file_lock.tla` | `crates/config`, `crates/durable` | `MutualExclusion`, `NoLostUpdate`, `NoFreshBreakIn`, `OwnerOnlyRelease` |
| 4 | `delegation-cancel/delegation_cancel.tla` | `crates/delegation`, `crates/harness` | `NoOrphanLiveChild`, `AbortedParentSettled` |
| 5 | `spawn-collect/spawn_collect.tla` | `crates/delegation`, `crates/harness` | `NeverReplayed`, `OneResult`, `KeepsRunning`, `DepthBounded`, `ReservationsWithinLimit` |
| 6 | `root-run/root_run.tla` | `crates/session-core`, `crates/harness` | `EndsOnce`, `NotFailedWhenFinished`, `NoLostRun`, `NoInventedRun` |
| 7 | `conversation-observer/conversation_observer.tla` | `crates/session-core` | `DeliveredOnce`, `NoLostMessage`, `NoRepeatedTopic`, `IdentitySafe`, `PublicationSafe` |
| 8 | `goal-driver/goal_driver.tla` | `crates/session-core`, `crates/harness` | `NoSelfWait`, `NoWaitCycle`, `NoOrphanJob`, `JobFollowsStatus` |
| 9 | `schedule-fire/schedule_fire.tla` | `crates/session-core`, `crates/kernel-apis` | `AtMostOneWorker`, `SettlementBeforeSend` |
| 10 | `daemon-election/daemon_election.tla` | `crates/daemon` | `SingleActiveCoordinator`, `LiveSocketsProtected`, `NoLiveServerKilled` |
| 11 | `worker-ownership/worker_ownership.tla` | `crates/daemon` | `StaysWhereItChose`, `NoDemandLeak`, `RetiresWhenIdle`, `OneRunPerSlot`, `OneDeliveryInFlight` |
| 12 | `pr-watch/pr_watch.tla` | `crates/review` | `NoUnchangedWake`, `NoWakeAfterCancel`, `OneRegistration`, `StopsAtTerminal` |
| 13 | `verifier-receipt/verifier_receipt.tla` | `crates/verify-store`, `crates/delegation` | `ReceiptMatchesVerifiedCommit`, `NoUnverifiedMerge`, `NoStaleVerdict` |
